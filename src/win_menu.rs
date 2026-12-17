#![cfg(windows)]
#![allow(unsafe_op_in_unsafe_fn)]

use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, SetBkColor, SetTextColor, UpdateWindow,
    DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL, HBRUSH, HDC, HFONT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, INITCOMMONCONTROLSEX, ICC_PROGRESS_CLASS, PBM_SETMARQUEE, PBM_SETPOS,
    PBM_SETRANGE32, PBS_MARQUEE, PBS_SMOOTH, PROGRESS_CLASSW,
};
use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::archive;
use crate::gui_win32::{
    enable_dark_titlebar, msg_box, pick_folder, pick_save_archive, to_wide, COL_BG, COL_TEXT,
};
use crate::i18n::tr;

const ARCHIVE_EXTS: &[&str] = &[".zip", ".7z", ".tar", ".gz", ".tgz", ".zpk"];
const LEGACY_EXTS: &[&str] = &[".zip", ".7z", ".tar", ".gz", ".tgz", ".nrar", ".zpk"];
const PACK_IDS: &[&str] = &["01_zip", "02_7z", "03_zpk", "04_ask"];
const EXTRACT_IDS: &[&str] = &["01_here", "02_sub", "03_ask", "04_open", "05_test"];
const WM_PROG_UPDATE: u32 = WM_APP + 2;

unsafe fn set_reg_sz(subkey: &str, name: Option<&str>, val: &str) -> io::Result<()> {
    let sk = to_wide(subkey);
    let mut hkey: HKEY = null_mut();
    let rc = RegCreateKeyExW(
        HKEY_CURRENT_USER,
        sk.as_ptr(),
        0,
        null_mut(),
        REG_OPTION_NON_VOLATILE,
        KEY_WRITE,
        null(),
        &mut hkey,
        null_mut(),
    );
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    let nw = name.map(to_wide);
    let vw = to_wide(val);
    let rc2 = RegSetValueExW(
        hkey,
        nw.as_ref().map_or(null(), |v| v.as_ptr()),
        0,
        REG_SZ,
        vw.as_ptr() as *const u8,
        (vw.len() * 2) as u32,
    );
    RegCloseKey(hkey);
    if rc2 != 0 {
        return Err(io::Error::from_raw_os_error(rc2 as i32));
    }
    Ok(())
}

unsafe fn del_reg_tree(subkey: &str) {
    let k = to_wide(subkey);
    let _ = RegDeleteTreeW(HKEY_CURRENT_USER, k.as_ptr());
}

unsafe fn cleanup_all_menus() {
    for target in ["*", "Directory"] {
        del_reg_tree(&format!("Software\\Classes\\{target}\\shell\\NewRAR"));
        del_reg_tree(&format!("Software\\Classes\\{target}\\shell\\ZPack"));
        for id in PACK_IDS {
            del_reg_tree(&format!("Software\\Classes\\{target}\\shell\\ZPack_{id}"));
        }
    }
    for ext in LEGACY_EXTS {
        del_reg_tree(&format!("Software\\Classes\\SystemFileAssociations\\{ext}\\shell\\NewRAR"));
        del_reg_tree(&format!("Software\\Classes\\SystemFileAssociations\\{ext}\\shell\\ZPack"));
        for id in EXTRACT_IDS {
            del_reg_tree(&format!("Software\\Classes\\SystemFileAssociations\\{ext}\\shell\\ZPack_{id}"));
        }
    }
    del_reg_tree("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\NewRAR");
}

unsafe fn register_flat_items(root: &str, exe: &str, items: &[(&str, &str, &str)]) -> io::Result<()> {
    for (id, label, args) in items {
        let key = format!("Software\\Classes\\{root}\\shell\\ZPack_{id}");
        let full_label = format!("ZPack: {label}");
        set_reg_sz(&key, None, &full_label)?;
        set_reg_sz(&key, Some("MUIVerb"), &full_label)?;
        set_reg_sz(&key, Some("Icon"), &format!("{exe},0"))?;
        set_reg_sz(&format!("{key}\\command"), None, &format!("\"{exe}\" {args}"))?;
    }
    Ok(())
}

unsafe fn register_file_icons(exe: &str) -> io::Result<()> {
    let prog_id = "ZPack.Archive";
    let base = format!("Software\\Classes\\{prog_id}");
    set_reg_sz(&base, None, "ZPack Archive")?;
    set_reg_sz(&format!("{base}\\DefaultIcon"), None, &format!("{exe},0"))?;
    set_reg_sz(&format!("{base}\\shell\\open\\command"), None, &format!("\"{exe}\" \"%1\""))?;
    for ext in ARCHIVE_EXTS {
        let ext_key = format!("Software\\Classes\\{ext}");
        set_reg_sz(&ext_key, None, prog_id)?;
        set_reg_sz(&format!("{ext_key}\\DefaultIcon"), None, &format!("{exe},0"))?;
        set_reg_sz(&format!("{ext_key}\\OpenWithProgids"), Some(prog_id), "")?;
    }
    SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null());
    Ok(())
}

unsafe fn unregister_file_icons() {
    del_reg_tree("Software\\Classes\\ZPack.Archive");
    for ext in ARCHIVE_EXTS {
        del_reg_tree(&format!("Software\\Classes\\{ext}\\DefaultIcon"));
        del_reg_tree(&format!("Software\\Classes\\{ext}"));
    }
    SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null());
}

pub fn install_context_menu() -> io::Result<()> {
    let s = tr();
    let exe = env::current_exe()?.to_string_lossy().into_owned();
    let pack_items = [
        ("01_zip", s.ctx_pack_zip, "--ctx-pack-zip \"%1\""),
        ("02_7z", s.ctx_pack_7z, "--ctx-pack-7z \"%1\""),
        ("03_zpk", s.ctx_pack_zpk, "--ctx-pack-zpk \"%1\""),
        ("04_ask", s.ctx_pack_ask, "--ctx-pack-ask \"%1\""),
    ];
    let extract_items = [
        ("01_here", s.ctx_extract_here, "--ctx-extract-here \"%1\""),
        ("02_sub", s.ctx_extract_sub, "--ctx-extract-sub \"%1\""),
        ("03_ask", s.ctx_extract_ask, "--ctx-extract-ask \"%1\""),
        ("04_open", s.ctx_open, "\"%1\""),
        ("05_test", s.ctx_test, "--ctx-test \"%1\""),
    ];
    unsafe {
        cleanup_all_menus();
        for target in ["*", "Directory"] {
            register_flat_items(target, &exe, &pack_items)?;
        }
        for ext in ARCHIVE_EXTS {
            let assoc = format!("SystemFileAssociations\\{ext}");
            register_flat_items(&assoc, &exe, &extract_items)?;
        }
        register_file_icons(&exe)?;
    }
    Ok(())
}

pub fn uninstall_context_menu() -> io::Result<()> {
    unsafe {
        cleanup_all_menus();
        unregister_file_icons();
    }
    Ok(())
}

pub fn uninstall_app() {
    use std::os::windows::process::CommandExt;
    let s = tr();
    let _ = uninstall_context_menu();
    unsafe {
        del_reg_tree("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\ZPack");
    }
    if let Ok(appdata) = env::var("APPDATA") {
        let _ = std::fs::remove_file(PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\ZPack.lnk"));
    }
    if let Ok(profile) = env::var("USERPROFILE") {
        let _ = std::fs::remove_file(PathBuf::from(profile).join("Desktop\\ZPack.lnk"));
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let cmd = format!("ping 127.0.0.1 -n 2 > nul & rmdir /S /Q \"{}\"", dir.display());
            let _ = std::process::Command::new("cmd")
                .args(["/C", &cmd])
                .creation_flags(0x08000000)
                .spawn();
        }
    }
    unsafe {
        msg_box(null_mut(), s.uninst_title, s.uninst_done, false);
    }
}

enum ProgMsg {
    Progress(u64, u64, String),
    Done(Result<Option<String>, String>),
}

struct ProgState {
    label: HWND,
    bar: HWND,
    br_bg: HBRUSH,
    marquee: bool,
    cancel: Arc<AtomicBool>,
    rx: Receiver<ProgMsg>,
    result: Option<Result<Option<String>, String>>,
}

fn fmt_mb(b: u64) -> String {
    if b < 1024 * 1024 { format!("{:.1} KB", b as f64 / 1024.0) }
    else { format!("{:.2} MB", b as f64 / 1048576.0) }
}

unsafe extern "system" fn prog_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ProgState;
    let s = tr();
    match msg {
        WM_CTLCOLORSTATIC if !ptr.is_null() => {
            let st = &*ptr;
            let hdc = wp as HDC;
            SetTextColor(hdc, COL_TEXT);
            SetBkColor(hdc, COL_BG);
            st.br_bg as LRESULT
        }
        WM_CLOSE if !ptr.is_null() => {
            let st = &*ptr;
            st.cancel.store(true, Ordering::Relaxed);
            DestroyWindow(hwnd);
            0
        }
        WM_PROG_UPDATE if !ptr.is_null() => {
            let st = &mut *ptr;
            while let Ok(m) = st.rx.try_recv() {
                match m {
                    ProgMsg::Progress(done, total, name) => {
                        let text = if total > 0 {
                            if st.marquee {
                                st.marquee = false;
                                SendMessageW(st.bar, PBM_SETMARQUEE, 0, 0);
                            }
                            let pos = ((done.min(total) as u128 * 1000) / total as u128) as WPARAM;
                            SendMessageW(st.bar, PBM_SETPOS, pos, 0);
                            format!("{}%  ({} / {})  {}", pos / 10, fmt_mb(done), fmt_mb(total), name)
                        } else {
                            if !st.marquee {
                                st.marquee = true;
                                let style = GetWindowLongPtrW(st.bar, GWL_STYLE) as u32;
                                SetWindowLongPtrW(st.bar, GWL_STYLE, (style | PBS_MARQUEE) as isize);
                                SendMessageW(st.bar, PBM_SETMARQUEE, 1, 30);
                            }
                            format!("{} {}  {}", s.prog_processed, fmt_mb(done), name)
                        };
                        let w = to_wide(&text);
                        SetWindowTextW(st.label, w.as_ptr());
                    }
                    ProgMsg::Done(res) => {
                        st.result = Some(res);
                        DestroyWindow(hwnd);
                        return 0;
                    }
                }
            }
            0
        }
        WM_DESTROY => {
            if !ptr.is_null() {
                (*ptr).cancel.store(true, Ordering::Relaxed);
            }
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn run_with_progress<F>(title: &str, work: F) -> Result<Option<String>, String>
where
    F: FnOnce(&mut dyn FnMut(u64, u64, &str) -> bool) -> Result<Option<String>, String> + Send + 'static,
{
    let s = tr();
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS,
        };
        InitCommonControlsEx(&icc);

        let hinst = GetModuleHandleW(null());
        let cls = to_wide("ZPackProgWnd");
        let br_bg = CreateSolidBrush(COL_BG);
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(prog_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: {
                let ic = LoadIconW(hinst, 1 as *const u16);
                if ic.is_null() { LoadIconW(null_mut(), IDI_APPLICATION) } else { ic }
            },
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: br_bg,
            lpszMenuName: null(),
            lpszClassName: cls.as_ptr(),
        };
        RegisterClassW(&wc);

        let (win_w, win_h) = (460, 134);
        let x = (GetSystemMetrics(SM_CXSCREEN) - win_w) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - win_h) / 2;
        let tw = to_wide(title);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST,
            cls.as_ptr(),
            tw.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            x, y, win_w, win_h, null_mut(), null_mut(), hinst, null(),
        );
        enable_dark_titlebar(hwnd);

        let font_name = to_wide("Segoe UI");
        let font: HFONT = CreateFontW(
            -15, 0, 0, 0, FW_NORMAL as i32, 0, 0, 0, DEFAULT_CHARSET as u32,
            0, 0, 0, (DEFAULT_PITCH | FF_DONTCARE) as u32, font_name.as_ptr(),
        );
        let st_cls = to_wide("STATIC");
        let init_lbl = to_wide(s.prog_preparing);
        let label = CreateWindowExW(
            0, st_cls.as_ptr(), init_lbl.as_ptr(),
            WS_CHILD | WS_VISIBLE | 0x000C | 0x8000,
            18, 18, 412, 22, hwnd, null_mut(), hinst, null(),
        );
        SendMessageW(label, WM_SETFONT, font as WPARAM, 1);

        let bar = CreateWindowExW(
            0, PROGRESS_CLASSW, null(),
            WS_CHILD | WS_VISIBLE | PBS_SMOOTH,
            18, 52, 412, 22, hwnd, null_mut(), hinst, null(),
        );
        SendMessageW(bar, PBM_SETRANGE32, 0, 1000);

        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let mut state = Box::new(ProgState {
            label, bar, br_bg, marquee: false, cancel: cancel.clone(), rx, result: None,
        });
        let st_ptr: *mut ProgState = &mut *state;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, st_ptr as isize);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);

        let hwnd_val = hwnd as isize;
        let worker_cancel = cancel.clone();
        let worker = thread::spawn(move || {
            let mut last = Instant::now() - Duration::from_millis(100);
            let mut cb = |done: u64, total: u64, name: &str| -> bool {
                if worker_cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last.elapsed() >= Duration::from_millis(30) || (total > 0 && done >= total) {
                    last = Instant::now();
                    let _ = tx.send(ProgMsg::Progress(done, total, name.to_string()));
                    PostMessageW(hwnd_val as HWND, WM_PROG_UPDATE, 0, 0);
                }
                true
            };
            let res = work(&mut cb);
            let _ = tx.send(ProgMsg::Done(res));
            PostMessageW(hwnd_val as HWND, WM_PROG_UPDATE, 0, 0);
        });

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let was_cancelled = cancel.load(Ordering::Relaxed) && state.result.is_none();
        cancel.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_millis(400);
        while !worker.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(15));
        }
        if !worker.is_finished() {
            // Force immediate process exit so Windows releases all open file handles at once.
            std::process::exit(0);
        }
        let _ = worker.join();
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        DeleteObject(font);
        DeleteObject(br_bg);
        if was_cancelled {
            Ok(None)
        } else {
            state.result.unwrap_or(Ok(None))
        }
    }
}

fn map_op_err(prefix: &str, e: io::Error) -> Result<Option<String>, String> {
    if e.kind() == io::ErrorKind::Interrupted {
        Ok(None)
    } else {
        Err(format!("{prefix}: {e}"))
    }
}

pub fn handle_ctx_action(action: &str, target: &Path) {
    let s = tr();
    let parent = target.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
    let stem = archive::archive_stem(target);
    let target_buf = target.to_path_buf();

    let res = match action {
        "--ctx-pack-zip" => {
            let out = parent.join(format!("{stem}.zip"));
            run_with_progress(&format!("{} {stem}.zip", s.prog_packing_to), move |cb| {
                match archive::compress_with_progress(&out, &[target_buf], false, cb) {
                    Ok(_) => Ok(None),
                    Err(e) => map_op_err(s.msg_pack_err, e),
                }
            })
        }
        "--ctx-pack-7z" => {
            let out = parent.join(format!("{stem}.7z"));
            run_with_progress(&format!("{} {stem}.7z", s.prog_packing_to), move |cb| {
                match archive::compress_with_progress(&out, &[target_buf], false, cb) {
                    Ok(_) => Ok(None),
                    Err(e) => map_op_err(s.msg_pack_err, e),
                }
            })
        }
        "--ctx-pack-zpk" => {
            let out = parent.join(format!("{stem}.zpk"));
            run_with_progress(&format!("{} {stem}.zpk", s.prog_packing_to), move |cb| {
                match archive::compress_with_progress(&out, &[target_buf], false, cb) {
                    Ok(_) => Ok(None),
                    Err(e) => map_op_err(s.msg_pack_err, e),
                }
            })
        }
        "--ctx-pack-ask" => {
            let Some(out) = (unsafe { pick_save_archive(null_mut(), "zip") }) else { return; };
            let title = format!("{} {}", s.prog_packing_to, out.file_name().unwrap_or_default().to_string_lossy());
            run_with_progress(&title, move |cb| {
                match archive::compress_with_progress(&out, &[target_buf], false, cb) {
                    Ok(_) => Ok(None),
                    Err(e) => map_op_err(s.msg_pack_err, e),
                }
            })
        }
        "--ctx-extract-here" => {
            let dest = archive::smart_extract_dir(&target_buf, &parent);
            let created_sub = dest != parent && !dest.exists();
            let title = if dest != parent {
                format!("{} {stem}\\", s.prog_extract_smart)
            } else {
                s.prog_extract_here.to_string()
            };
            run_with_progress(&title, move |cb| {
                match archive::extract_with_progress(&target_buf, &dest, false, false, cb) {
                    Ok(_) => Ok(None),
                    Err(e) => {
                        if created_sub && e.kind() == io::ErrorKind::Interrupted {
                            let _ = std::fs::remove_dir_all(&dest);
                        }
                        map_op_err(s.msg_extract_err, e)
                    }
                }
            })
        }
        "--ctx-extract-sub" => {
            let dest = parent.join(&stem);
            let created_sub = !dest.exists();
            run_with_progress(&format!("{} {stem}\\", s.prog_extract_to), move |cb| {
                match archive::extract_with_progress(&target_buf, &dest, false, false, cb) {
                    Ok(_) => Ok(None),
                    Err(e) => {
                        if created_sub && e.kind() == io::ErrorKind::Interrupted {
                            let _ = std::fs::remove_dir_all(&dest);
                        }
                        map_op_err(s.msg_extract_err, e)
                    }
                }
            })
        }
        "--ctx-extract-ask" => {
            let Some(dest) = (unsafe { pick_folder(null_mut(), s.dlg_pick_extract_dir) }) else { return; };
            run_with_progress(s.prog_extracting, move |cb| {
                match archive::extract_with_progress(&target_buf, &dest, false, false, cb) {
                    Ok(_) => Ok(None),
                    Err(e) => map_op_err(s.msg_extract_err, e),
                }
            })
        }
        "--ctx-test" => run_with_progress(s.prog_testing, move |cb| {
            match archive::extract_with_progress(&target_buf, Path::new("."), false, true, cb) {
                Ok(st) => Ok(Some(format!("{} ({} {}, {} B)", s.msg_test_ok, st.files, s.files_unit, st.orig_bytes))),
                Err(e) => map_op_err(s.msg_test_err, e),
            }
        }),
        _ => Ok(None),
    };

    unsafe {
        match res {
            Ok(Some(info)) => msg_box(null_mut(), "ZPack", &info, false),
            Err(err) => msg_box(null_mut(), s.msg_err_title, &err, true),
            Ok(None) => {}
        }
    }
}
