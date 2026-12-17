#![cfg(windows)]
#![allow(unsafe_op_in_unsafe_fn)]

use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, COLOR_BTNFACE, DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL, HFONT,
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
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::archive;
use crate::gui_win32::{msg_box, pick_folder, pick_save_archive, to_wide};

const ARCHIVE_EXTS: &[&str] = &[".zip", ".7z", ".tar", ".gz", ".tgz", ".nrar"];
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

unsafe fn register_cascade(root: &str, exe: &str, items: &[(&str, &str, &str)]) -> io::Result<()> {
    let base = format!("Software\\Classes\\{root}\\shell\\NewRAR");
    set_reg_sz(&base, Some("MUIVerb"), "NewRAR")?;
    set_reg_sz(&base, Some("SubCommands"), "")?;
    set_reg_sz(&base, Some("Icon"), &format!("{exe},0"))?;
    for (id, label, args) in items {
        let item_key = format!("{base}\\shell\\{id}");
        set_reg_sz(&item_key, Some("MUIVerb"), label)?;
        let cmd_key = format!("{item_key}\\command");
        set_reg_sz(&cmd_key, None, &format!("\"{exe}\" {args}"))?;
    }
    Ok(())
}

pub fn install_context_menu() -> io::Result<()> {
    let exe = env::current_exe()?.to_string_lossy().into_owned();
    let pack_items = [
        ("01_zip", "快速添加到 .zip (&Z)", "--ctx-pack-zip \"%1\""),
        ("02_7z", "快速添加到 .7z (&7)", "--ctx-pack-7z \"%1\""),
        ("03_nrar", "快速添加到 .nrar (&N)", "--ctx-pack-nrar \"%1\""),
        ("04_ask", "添加到压缩文件... (&A)", "--ctx-pack-ask \"%1\""),
    ];
    let extract_items = [
        ("01_here", "解压到当前文件夹 (&H)", "--ctx-extract-here \"%1\""),
        ("02_sub", "解压到同名文件夹 (&F)", "--ctx-extract-sub \"%1\""),
        ("03_ask", "解压文件... (&E)", "--ctx-extract-ask \"%1\""),
        ("04_open", "用 NewRAR 打开 (&O)", "\"%1\""),
        ("05_test", "测试压缩文件 (&T)", "--ctx-test \"%1\""),
    ];
    unsafe {
        for target in ["*", "Directory"] {
            register_cascade(target, &exe, &pack_items)?;
        }
        for ext in ARCHIVE_EXTS {
            let assoc = format!("SystemFileAssociations\\{ext}");
            register_cascade(&assoc, &exe, &extract_items)?;
        }
    }
    Ok(())
}

pub fn uninstall_context_menu() -> io::Result<()> {
    unsafe {
        for target in ["*", "Directory"] {
            let key = to_wide(&format!("Software\\Classes\\{target}\\shell\\NewRAR"));
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr());
        }
        for ext in ARCHIVE_EXTS {
            let key = to_wide(&format!("Software\\Classes\\SystemFileAssociations\\{ext}\\shell\\NewRAR"));
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr());
        }
    }
    Ok(())
}

pub fn uninstall_app() {
    use std::os::windows::process::CommandExt;
    let _ = uninstall_context_menu();
    unsafe {
        let uninst = to_wide("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\NewRAR");
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, uninst.as_ptr());
    }
    if let Ok(appdata) = env::var("APPDATA") {
        let _ = std::fs::remove_file(PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\NewRAR.lnk"));
    }
    if let Ok(profile) = env::var("USERPROFILE") {
        let _ = std::fs::remove_file(PathBuf::from(profile).join("Desktop\\NewRAR.lnk"));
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
        msg_box(null_mut(), "NewRAR 卸载", "已成功卸载 NewRAR 并清理右键菜单与快捷方式。", false);
    }
}

fn stem_for_archive(p: &Path) -> String {
    let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "archive".into());
    if name.to_ascii_lowercase().ends_with(".tar.gz") {
        name[..name.len() - 7].to_string()
    } else {
        p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(name)
    }
}

enum ProgMsg {
    Progress(u64, u64, String),
    Done(Result<Option<String>, String>),
}

struct ProgState {
    label: HWND,
    bar: HWND,
    marquee: bool,
    rx: Receiver<ProgMsg>,
    result: Option<Result<Option<String>, String>>,
}

fn fmt_mb(b: u64) -> String {
    if b < 1024 * 1024 { format!("{:.1} KB", b as f64 / 1024.0) }
    else { format!("{:.2} MB", b as f64 / 1048576.0) }
}

unsafe extern "system" fn prog_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ProgState;
    match msg {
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
                            format!("已处理 {}  {}", fmt_mb(done), name)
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
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn run_with_progress<F>(title: &str, work: F) -> Result<Option<String>, String>
where
    F: FnOnce(&mut dyn FnMut(u64, u64, &str)) -> Result<Option<String>, String> + Send + 'static,
{
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS,
        };
        InitCommonControlsEx(&icc);

        let hinst = GetModuleHandleW(null());
        let cls = to_wide("NewRARProgWnd");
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
            hbrBackground: (COLOR_BTNFACE + 1) as _,
            lpszMenuName: null(),
            lpszClassName: cls.as_ptr(),
        };
        RegisterClassW(&wc);

        let (win_w, win_h) = (440, 128);
        let x = (GetSystemMetrics(SM_CXSCREEN) - win_w) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - win_h) / 2;
        let tw = to_wide(title);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST,
            cls.as_ptr(),
            tw.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            x, y, win_w, win_h, null_mut(), null_mut(), hinst, null(),
        );

        let font_name = to_wide("Segoe UI");
        let font: HFONT = CreateFontW(
            -14, 0, 0, 0, FW_NORMAL as i32, 0, 0, 0, DEFAULT_CHARSET as u32,
            0, 0, 0, (DEFAULT_PITCH | FF_DONTCARE) as u32, font_name.as_ptr(),
        );
        let st_cls = to_wide("STATIC");
        let init_lbl = to_wide("正在准备...");
        let label = CreateWindowExW(
            0, st_cls.as_ptr(), init_lbl.as_ptr(),
            WS_CHILD | WS_VISIBLE | SS_LEFTNOWORDWRAP as u32,
            16, 16, 396, 22, hwnd, null_mut(), hinst, null(),
        );
        SendMessageW(label, WM_SETFONT, font as WPARAM, 1);

        let bar = CreateWindowExW(
            0, PROGRESS_CLASSW, null(),
            WS_CHILD | WS_VISIBLE | PBS_SMOOTH,
            16, 48, 396, 24, hwnd, null_mut(), hinst, null(),
        );
        SendMessageW(bar, PBM_SETRANGE32, 0, 1000);

        let (tx, rx) = mpsc::channel();
        let mut state = Box::new(ProgState { label, bar, marquee: false, rx, result: None });
        let st_ptr: *mut ProgState = &mut *state;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, st_ptr as isize);

        let hwnd_val = hwnd as isize;
        thread::spawn(move || {
            let mut last = Instant::now() - Duration::from_millis(100);
            let mut cb = |done: u64, total: u64, name: &str| {
                if last.elapsed() >= Duration::from_millis(30) || (total > 0 && done >= total) {
                    last = Instant::now();
                    let _ = tx.send(ProgMsg::Progress(done, total, name.to_string()));
                    unsafe { PostMessageW(hwnd_val as HWND, WM_PROG_UPDATE, 0, 0); }
                }
            };
            let res = work(&mut cb);
            let _ = tx.send(ProgMsg::Done(res));
            unsafe { PostMessageW(hwnd_val as HWND, WM_PROG_UPDATE, 0, 0); }
        });

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        state.result.unwrap_or(Ok(None))
    }
}

pub fn handle_ctx_action(action: &str, target: &Path) {
    let parent = target.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
    let stem = stem_for_archive(target);
    let target_buf = target.to_path_buf();

    let res = match action {
        "--ctx-pack-zip" => {
            let out = parent.join(format!("{stem}.zip"));
            run_with_progress(&format!("NewRAR - 正在压缩到 {stem}.zip"), move |cb| {
                archive::compress_with_progress(&out, &[target_buf], false, cb)
                    .map(|_| None)
                    .map_err(|e| format!("压缩失败：{e}"))
            })
        }
        "--ctx-pack-7z" => {
            let out = parent.join(format!("{stem}.7z"));
            run_with_progress(&format!("NewRAR - 正在压缩到 {stem}.7z"), move |cb| {
                archive::compress_with_progress(&out, &[target_buf], false, cb)
                    .map(|_| None)
                    .map_err(|e| format!("压缩失败：{e}"))
            })
        }
        "--ctx-pack-nrar" => {
            let out = parent.join(format!("{stem}.nrar"));
            run_with_progress(&format!("NewRAR - 正在压缩到 {stem}.nrar"), move |cb| {
                archive::compress_with_progress(&out, &[target_buf], false, cb)
                    .map(|_| None)
                    .map_err(|e| format!("压缩失败：{e}"))
            })
        }
        "--ctx-pack-ask" => {
            let Some(out) = (unsafe { pick_save_archive(null_mut(), "zip") }) else { return; };
            let title = format!("NewRAR - 正在压缩到 {}", out.file_name().unwrap_or_default().to_string_lossy());
            run_with_progress(&title, move |cb| {
                archive::compress_with_progress(&out, &[target_buf], false, cb)
                    .map(|_| None)
                    .map_err(|e| format!("压缩失败：{e}"))
            })
        }
        "--ctx-extract-here" => {
            let dest = archive::smart_extract_dir(&target_buf, &parent);
            let title = if dest != parent {
                format!("NewRAR - 正在智能解压到 {stem}\\")
            } else {
                "NewRAR - 正在解压到当前文件夹".to_string()
            };
            run_with_progress(&title, move |cb| {
                archive::extract_with_progress(&target_buf, &dest, false, false, cb)
                    .map(|_| None)
                    .map_err(|e| format!("解压失败：{e}"))
            })
        }
        "--ctx-extract-sub" => {
            let dest = parent.join(&stem);
            run_with_progress(&format!("NewRAR - 正在解压到 {stem}\\"), move |cb| {
                archive::extract_with_progress(&target_buf, &dest, false, false, cb)
                    .map(|_| None)
                    .map_err(|e| format!("解压失败：{e}"))
            })
        }
        "--ctx-extract-ask" => {
            let Some(dest) = (unsafe { pick_folder(null_mut(), "选择解压目标文件夹") }) else { return; };
            run_with_progress("NewRAR - 正在解压...", move |cb| {
                archive::extract_with_progress(&target_buf, &dest, false, false, cb)
                    .map(|_| None)
                    .map_err(|e| format!("解压失败：{e}"))
            })
        }
        "--ctx-test" => run_with_progress("NewRAR - 正在测试压缩包...", move |cb| {
            archive::extract_with_progress(&target_buf, Path::new("."), false, true, cb)
                .map(|s| Some(format!("校验通过：共 {} 个文件完整无损（{} 字节）", s.files, s.orig_bytes)))
                .map_err(|e| format!("校验失败：{e}"))
        }),
        _ => Ok(None),
    };

    unsafe {
        match res {
            Ok(Some(info)) => msg_box(null_mut(), "NewRAR", &info, false),
            Err(err) => msg_box(null_mut(), "NewRAR 错误", &err, true),
            Ok(None) => {}
        }
    }
}
