#![cfg(windows)]
#![allow(unsafe_op_in_unsafe_fn)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, MAX_PATH, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, COLOR_BTNFACE, DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL, HFONT,
};
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, INITCOMMONCONTROLSEX, ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES,
    LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVIF_TEXT,
    LVITEMW, LVM_DELETEALLITEMS, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETITEMTEXTW,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVS_EX_FULLROWSELECT, LVS_EX_GRIDLINES, LVS_REPORT,
    LVS_SHOWSELALWAYS, SBARS_SIZEGRIP, SB_SETTEXTW, STATUSCLASSNAMEW, WC_LISTVIEWW,
};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST,
    OFN_OVERWRITEPROMPT, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, SHBrowseForFolderW, SHGetPathFromIDListW,
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, HDROP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::archive::{self, EntryInfo};
use crate::i18n::tr;
use crate::win_menu;

const ID_BTN_OPEN: usize = 101;
const ID_BTN_ADD: usize = 102;
const ID_BTN_ADD_DIR: usize = 103;
const ID_BTN_EXTRACT: usize = 104;
const ID_BTN_TEST: usize = 105;
const ID_COMBO_FMT: usize = 106;
const ID_BTN_MENU: usize = 107;
const ID_LISTVIEW: usize = 108;
const ID_STATUS: usize = 109;
const ID_CTX_EXTRACT_HERE: usize = 201;
const ID_CTX_UNINSTALL_MENU: usize = 202;
const WM_WORKER_DONE: u32 = WM_APP + 1;

enum WorkerMsg {
    Listed(PathBuf, Result<Vec<EntryInfo>, String>),
    ActionDone(String, Option<PathBuf>),
}

struct AppState {
    lv: HWND,
    status: HWND,
    combo: HWND,
    current_archive: Option<PathBuf>,
    tx: Sender<WorkerMsg>,
    rx: Receiver<WorkerMsg>,
}

pub(crate) fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

pub(crate) unsafe fn msg_box(owner: HWND, title: &str, text: &str, is_err: bool) {
    let t = to_wide(title);
    let m = to_wide(text);
    let flags = MB_OK | if is_err { MB_ICONERROR } else { MB_ICONINFORMATION };
    MessageBoxW(owner, m.as_ptr(), t.as_ptr(), flags);
}

fn fmt_size(b: u64) -> String {
    if b < 1024 { format!("{b} B") }
    else if b < 1024 * 1024 { format!("{:.1} KB", b as f64 / 1024.0) }
    else { format!("{:.2} MB", b as f64 / 1048576.0) }
}

unsafe fn set_status(hwnd_status: HWND, text: &str) {
    let w = to_wide(text);
    SendMessageW(hwnd_status, SB_SETTEXTW, 0, w.as_ptr() as LPARAM);
}

unsafe fn populate_list(lv: HWND, entries: &[EntryInfo]) {
    SendMessageW(lv, LVM_DELETEALLITEMS, 0, 0);
    for (idx, e) in entries.iter().enumerate() {
        let mut name_w = to_wide(&e.name);
        let mut item: LVITEMW = std::mem::zeroed();
        item.mask = LVIF_TEXT;
        item.iItem = idx as i32;
        item.pszText = name_w.as_mut_ptr();
        SendMessageW(lv, LVM_INSERTITEMW, 0, &item as *const _ as LPARAM);

        let ratio = if e.orig_size == 0 || e.packed_size == 0 {
            "-".to_string()
        } else {
            format!("{:.1}%", e.packed_size as f64 * 100.0 / e.orig_size as f64)
        };
        let crc = e.crc32.map(|c| format!("{c:08X}")).unwrap_or_else(|| "-".into());
        let cols = [
            fmt_size(e.orig_size),
            if e.packed_size == 0 { "-".into() } else { fmt_size(e.packed_size) },
            ratio,
            crc,
        ];
        for (c, val) in cols.iter().enumerate() {
            let mut vw = to_wide(val);
            let mut sub: LVITEMW = std::mem::zeroed();
            sub.iSubItem = (c + 1) as i32;
            sub.pszText = vw.as_mut_ptr();
            SendMessageW(lv, LVM_SETITEMTEXTW, idx, &sub as *const _ as LPARAM);
        }
    }
}

unsafe fn pick_open_archive(owner: HWND) -> Option<PathBuf> {
    let filter: Vec<u16> = tr().filter_archives.encode_utf16().collect();
    let mut buf = vec![0u16; 4096];
    let mut ofn: OPENFILENAMEW = std::mem::zeroed();
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST;
    if GetOpenFileNameW(&mut ofn) != 0 {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..end])))
    } else {
        None
    }
}

unsafe fn pick_input_files(owner: HWND) -> Vec<PathBuf> {
    let filter: Vec<u16> = tr().filter_all.encode_utf16().collect();
    let mut buf = vec![0u16; 32768];
    let mut ofn: OPENFILENAMEW = std::mem::zeroed();
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.Flags = OFN_EXPLORER | OFN_ALLOWMULTISELECT | OFN_FILEMUSTEXIST;
    if GetOpenFileNameW(&mut ofn) == 0 { return Vec::new(); }

    let mut parts = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        let len = buf[i..].iter().position(|&c| c == 0).unwrap_or(0);
        if len == 0 { break; }
        parts.push(String::from_utf16_lossy(&buf[i..i + len]));
        i += len + 1;
    }
    if parts.len() == 1 {
        vec![PathBuf::from(&parts[0])]
    } else if parts.len() > 1 {
        let dir = PathBuf::from(&parts[0]);
        parts[1..].iter().map(|f| dir.join(f)).collect()
    } else {
        Vec::new()
    }
}

pub(crate) unsafe fn pick_save_archive(owner: HWND, ext: &str) -> Option<PathBuf> {
    let filter: Vec<u16> = tr().filter_save.encode_utf16().collect();
    let mut buf = vec![0u16; 4096];
    let default_name = to_wide(&format!("archive.{ext}"));
    buf[..default_name.len()].copy_from_slice(&default_name);
    let mut ofn: OPENFILENAMEW = std::mem::zeroed();
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT;
    if GetSaveFileNameW(&mut ofn) != 0 {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..end])))
    } else {
        None
    }
}

pub(crate) unsafe fn pick_folder(owner: HWND, title: &str) -> Option<PathBuf> {
    let title_w = to_wide(title);
    let mut bi: BROWSEINFOW = std::mem::zeroed();
    bi.hwndOwner = owner;
    bi.lpszTitle = title_w.as_ptr();
    bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
    let pidl = SHBrowseForFolderW(&mut bi);
    if pidl.is_null() { return None; }
    let mut path = [0u16; MAX_PATH as usize];
    let ok = SHGetPathFromIDListW(pidl, path.as_mut_ptr());
    if ok != 0 {
        let end = path.iter().position(|&c| c == 0).unwrap_or(0);
        Some(PathBuf::from(String::from_utf16_lossy(&path[..end])))
    } else {
        None
    }
}

unsafe fn selected_ext(combo: HWND) -> &'static str {
    match SendMessageW(combo, CB_GETCURSEL, 0, 0) {
        0 => "zip",
        1 => "7z",
        2 => "tar.gz",
        3 => "tar",
        _ => "zpk",
    }
}

unsafe fn spawn_open(hwnd: HWND, st: &AppState, path: PathBuf) {
    let s = tr();
    set_status(st.status, &format!("{} {} ...", s.status_loading, path.display()));
    let tx = st.tx.clone();
    let hwnd_val = hwnd as isize;
    thread::spawn(move || {
        let res = archive::list(&path).map_err(|e| e.to_string());
        let _ = tx.send(WorkerMsg::Listed(path, res));
        unsafe { PostMessageW(hwnd_val as HWND, WM_WORKER_DONE, 0, 0); }
    });
}

unsafe fn spawn_pack(hwnd: HWND, st: &AppState, inputs: Vec<PathBuf>) {
    let s = tr();
    let ext = selected_ext(st.combo);
    let Some(out_arch) = pick_save_archive(hwnd, ext) else { return; };
    set_status(st.status, &format!("{} {} ...", s.status_packing, out_arch.display()));
    let tx = st.tx.clone();
    let hwnd_val = hwnd as isize;
    thread::spawn(move || {
        let msg = match archive::compress(&out_arch, &inputs, false) {
            Ok(st) => (
                format!("{}: {} {} ({} -> {})", s.msg_pack_ok, st.files, s.files_unit, fmt_size(st.orig_bytes), fmt_size(st.packed_bytes)),
                Some(out_arch),
            ),
            Err(e) => (format!("{}: {e}", s.msg_pack_err), None),
        };
        let _ = tx.send(WorkerMsg::ActionDone(msg.0, msg.1));
        unsafe { PostMessageW(hwnd_val as HWND, WM_WORKER_DONE, 0, 0); }
    });
}

unsafe fn spawn_extract(hwnd: HWND, st: &AppState, arch: PathBuf, dest: PathBuf) {
    let s = tr();
    set_status(st.status, &format!("{} {} ...", s.status_extracting, dest.display()));
    let tx = st.tx.clone();
    let hwnd_val = hwnd as isize;
    thread::spawn(move || {
        let res = match archive::extract(&arch, &dest, false, false) {
            Ok(st) => format!("{}: {} {} ({})", s.msg_extract_ok, st.files, s.files_unit, fmt_size(st.orig_bytes)),
            Err(e) => format!("{}: {e}", s.msg_extract_err),
        };
        let _ = tx.send(WorkerMsg::ActionDone(res, None));
        unsafe { PostMessageW(hwnd_val as HWND, WM_WORKER_DONE, 0, 0); }
    });
}

unsafe fn show_popup_menu(hwnd: HWND) {
    let s = tr();
    let menu = CreatePopupMenu();
    if menu.is_null() { return; }
    let items: &[(u32, usize, &str)] = &[
        (MF_STRING, ID_BTN_EXTRACT, s.pop_extract_to),
        (MF_STRING, ID_CTX_EXTRACT_HERE, s.pop_extract_here),
        (MF_STRING, ID_BTN_TEST, s.pop_test),
        (MF_SEPARATOR, 0, ""),
        (MF_STRING, ID_BTN_ADD, s.pop_add_files),
        (MF_STRING, ID_BTN_ADD_DIR, s.pop_add_dir),
        (MF_SEPARATOR, 0, ""),
        (MF_STRING, ID_BTN_MENU, s.pop_reg_menu),
        (MF_STRING, ID_CTX_UNINSTALL_MENU, s.pop_unreg_menu),
    ];
    for &(flags, id, label) in items {
        let lw = to_wide(label);
        AppendMenuW(menu, flags, id, if flags == MF_SEPARATOR { null() } else { lw.as_ptr() });
    }
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, null());
    DestroyMenu(menu);
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let st_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
    let s = tr();

    match msg {
        WM_SIZE if !st_ptr.is_null() => {
            let st = &*st_ptr;
            let w = (lp & 0xFFFF) as i32;
            let h = ((lp >> 16) & 0xFFFF) as i32;
            MoveWindow(st.lv, 8, 44, (w - 16).max(100), (h - 74).max(100), 1);
            SendMessageW(st.status, WM_SIZE, 0, 0);
            0
        }
        WM_CONTEXTMENU if !st_ptr.is_null() => {
            show_popup_menu(hwnd);
            0
        }
        WM_COMMAND if !st_ptr.is_null() => {
            let st = &mut *st_ptr;
            let id = wp & 0xFFFF;
            match id {
                ID_BTN_OPEN => {
                    if let Some(p) = pick_open_archive(hwnd) { spawn_open(hwnd, st, p); }
                }
                ID_BTN_ADD => {
                    let files = pick_input_files(hwnd);
                    if !files.is_empty() { spawn_pack(hwnd, st, files); }
                }
                ID_BTN_ADD_DIR => {
                    if let Some(dir) = pick_folder(hwnd, s.dlg_pick_pack_dir) {
                        spawn_pack(hwnd, st, vec![dir]);
                    }
                }
                ID_BTN_EXTRACT => {
                    let Some(arch) = st.current_archive.clone() else {
                        set_status(st.status, s.status_open_first);
                        return 0;
                    };
                    if let Some(dest) = pick_folder(hwnd, s.dlg_pick_extract_dir) {
                        spawn_extract(hwnd, st, arch, dest);
                    }
                }
                ID_CTX_EXTRACT_HERE => {
                    let Some(arch) = st.current_archive.clone() else {
                        set_status(st.status, s.status_open_first);
                        return 0;
                    };
                    let parent = arch.parent().unwrap_or_else(|| Path::new("."));
                    let dest = archive::smart_extract_dir(&arch, parent);
                    spawn_extract(hwnd, st, arch, dest);
                }
                ID_BTN_TEST => {
                    let Some(arch) = st.current_archive.clone() else {
                        set_status(st.status, s.status_open_first);
                        return 0;
                    };
                    set_status(st.status, s.status_testing);
                    let tx = st.tx.clone();
                    let hwnd_val = hwnd as isize;
                    thread::spawn(move || {
                        let res = match archive::extract(&arch, Path::new("."), false, true) {
                            Ok(st) => format!("{} ({} {}, {})", s.msg_test_ok, st.files, s.files_unit, fmt_size(st.orig_bytes)),
                            Err(e) => format!("{}: {e}", s.msg_test_err),
                        };
                        let _ = tx.send(WorkerMsg::ActionDone(res, None));
                        unsafe { PostMessageW(hwnd_val as HWND, WM_WORKER_DONE, 0, 0); }
                    });
                }
                ID_BTN_MENU => match win_menu::install_context_menu() {
                    Ok(()) => {
                        set_status(st.status, s.status_menu_installed);
                        msg_box(hwnd, "ZPack", s.msg_menu_ok, false);
                    }
                    Err(e) => msg_box(hwnd, s.msg_err_title, &format!("{}: {e}", s.msg_menu_err), true),
                },
                ID_CTX_UNINSTALL_MENU => match win_menu::uninstall_context_menu() {
                    Ok(()) => {
                        set_status(st.status, s.status_menu_removed);
                        msg_box(hwnd, "ZPack", s.msg_menu_uninst_ok, false);
                    }
                    Err(e) => msg_box(hwnd, s.msg_err_title, &format!("{}: {e}", s.msg_menu_uninst_err), true),
                },
                _ => {}
            }
            0
        }
        WM_DROPFILES if !st_ptr.is_null() => {
            let st = &*st_ptr;
            let hdrop = wp as HDROP;
            let count = DragQueryFileW(hdrop, u32::MAX, null_mut(), 0);
            let mut paths = Vec::with_capacity(count as usize);
            for i in 0..count {
                let mut buf = [0u16; MAX_PATH as usize];
                let len = DragQueryFileW(hdrop, i, buf.as_mut_ptr(), MAX_PATH) as usize;
                if len > 0 {
                    paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
                }
            }
            DragFinish(hdrop);
            if paths.len() == 1 && archive::Format::from_path(&paths[0]).is_some() {
                spawn_open(hwnd, st, paths.remove(0));
            } else if !paths.is_empty() {
                spawn_pack(hwnd, st, paths);
            }
            0
        }
        WM_WORKER_DONE if !st_ptr.is_null() => {
            let st = &mut *st_ptr;
            while let Ok(m) = st.rx.try_recv() {
                match m {
                    WorkerMsg::Listed(path, Ok(entries)) => {
                        let tot_o: u64 = entries.iter().map(|e| e.orig_size).sum();
                        let tot_p: u64 = entries.iter().map(|e| e.packed_size).sum();
                        populate_list(st.lv, &entries);
                        let title = to_wide(&format!("ZPack - {}", path.display()));
                        SetWindowTextW(hwnd, title.as_ptr());
                        set_status(
                            st.status,
                            &format!("{} {} | {} {} | {} {}", entries.len(), s.files_unit, s.orig_label, fmt_size(tot_o), s.packed_label, fmt_size(tot_p)),
                        );
                        st.current_archive = Some(path);
                    }
                    WorkerMsg::Listed(_, Err(e)) => set_status(st.status, &format!("{}: {e}", s.msg_open_err)),
                    WorkerMsg::ActionDone(msg, reopen) => {
                        set_status(st.status, &msg);
                        if let Some(p) = reopen { spawn_open(hwnd, st, p); }
                    }
                }
            }
            0
        }
        WM_DESTROY => {
            if !st_ptr.is_null() {
                drop(Box::from_raw(st_ptr));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn run(initial: Option<PathBuf>) {
    let s = tr();
    unsafe {
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES,
        };
        InitCommonControlsEx(&icc);

        let hinst = GetModuleHandleW(null());
        let cls_name = to_wide("ZPackMainWnd");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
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
            lpszClassName: cls_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let title = to_wide(s.app_title);
        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            840,
            540,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        DragAcceptFiles(hwnd, 1);

        let font_name = to_wide("Segoe UI");
        let font: HFONT = CreateFontW(
            -14, 0, 0, 0, FW_NORMAL as i32, 0, 0, 0, DEFAULT_CHARSET as u32,
            0, 0, 0, (DEFAULT_PITCH | FF_DONTCARE) as u32, font_name.as_ptr(),
        );
        let btn_cls = to_wide("BUTTON");
        let buttons = [
            (ID_BTN_OPEN, s.btn_open, 8, 70),
            (ID_BTN_ADD, s.btn_add_files, 84, 86),
            (ID_BTN_ADD_DIR, s.btn_add_dir, 176, 86),
            (ID_BTN_EXTRACT, s.btn_extract, 268, 86),
            (ID_BTN_TEST, s.btn_test, 360, 64),
            (ID_BTN_MENU, s.btn_reg_menu, 540, 114),
        ];
        for (id, label, x, w) in buttons {
            let lw = to_wide(label);
            let b = CreateWindowExW(
                0, btn_cls.as_ptr(), lw.as_ptr(),
                WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON as u32,
                x, 8, w, 28, hwnd, id as _, hinst, null(),
            );
            SendMessageW(b, WM_SETFONT, font as WPARAM, 1);
        }

        let combo_cls = to_wide("COMBOBOX");
        let combo = CreateWindowExW(
            0, combo_cls.as_ptr(), null(),
            WS_CHILD | WS_VISIBLE | CBS_DROPDOWNLIST as u32,
            432, 9, 100, 140, hwnd, ID_COMBO_FMT as _, hinst, null(),
        );
        SendMessageW(combo, WM_SETFONT, font as WPARAM, 1);
        for fmt in ["ZIP", "7Z", "TAR.GZ", "TAR", "ZPK"] {
            let fw = to_wide(fmt);
            SendMessageW(combo, CB_ADDSTRING, 0, fw.as_ptr() as LPARAM);
        }
        SendMessageW(combo, CB_SETCURSEL, 0, 0);

        let lv = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            WC_LISTVIEWW,
            null(),
            WS_CHILD | WS_VISIBLE | LVS_REPORT | LVS_SHOWSELALWAYS,
            8, 44, 808, 428, hwnd, ID_LISTVIEW as _, hinst, null(),
        );
        SendMessageW(lv, WM_SETFONT, font as WPARAM, 1);
        SendMessageW(
            lv,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            0,
            (LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES) as LPARAM,
        );
        let cols = [
            (s.col_name, 400, LVCFMT_LEFT),
            (s.col_orig, 100, LVCFMT_RIGHT),
            (s.col_packed, 100, LVCFMT_RIGHT),
            (s.col_ratio, 80, LVCFMT_RIGHT),
            (s.col_crc, 95, LVCFMT_LEFT),
        ];
        for (i, (text, width, fmt)) in cols.iter().enumerate() {
            let mut tw = to_wide(text);
            let mut col: LVCOLUMNW = std::mem::zeroed();
            col.mask = LVCF_FMT | LVCF_WIDTH | LVCF_TEXT;
            col.fmt = *fmt;
            col.cx = *width;
            col.pszText = tw.as_mut_ptr();
            SendMessageW(lv, LVM_INSERTCOLUMNW, i, &col as *const _ as LPARAM);
        }

        let status = CreateWindowExW(
            0, STATUSCLASSNAMEW, null(),
            WS_CHILD | WS_VISIBLE | SBARS_SIZEGRIP,
            0, 0, 0, 0, hwnd, ID_STATUS as _, hinst, null(),
        );
        set_status(status, s.status_ready);

        let (tx, rx) = mpsc::channel();
        let state = Box::new(AppState { lv, status, combo, current_archive: None, tx, rx });
        let st_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, st_ptr as isize);

        if let Some(p) = initial {
            spawn_open(hwnd, &*st_ptr, p);
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
