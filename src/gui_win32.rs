#![cfg(windows)]
#![allow(unsafe_op_in_unsafe_fn)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, MAX_PATH, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, InvalidateRect,
    RoundRect, SelectObject, SetBkColor, SetBkMode, SetTextColor, UpdateWindow, DEFAULT_CHARSET,
    DEFAULT_PITCH, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, PS_SOLID, TRANSPARENT,
};
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, SetWindowTheme, CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_NOTIFYITEMDRAW,
    CDRF_SKIPDEFAULT, DRAWITEMSTRUCT, HDF_RIGHT, HDI_FORMAT, HDI_TEXT, HDITEMW, HDM_GETITEMW,
    ICC_LISTVIEW_CLASSES, ICC_PROGRESS_CLASS, INITCOMMONCONTROLSEX, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS,
    LVM_GETHEADER, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETBKCOLOR, LVM_SETCOLUMNWIDTH,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMTEXTW, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, NMCUSTOMDRAW,
    NMHDR, NM_CUSTOMDRAW, ODS_SELECTED, PBM_SETMARQUEE, PBM_SETPOS, PBM_SETRANGE32, PBS_MARQUEE,
    PBS_SMOOTH, PROGRESS_CLASSW, WC_LISTVIEWW,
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

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

// Rust-inspired Carbon Dark palette
pub(crate) const COL_BG: u32 = rgb(22, 25, 32);        // #161920
pub(crate) const COL_HEADER: u32 = rgb(29, 33, 43);    // #1D212B
pub(crate) const COL_LIST: u32 = rgb(17, 20, 26);      // #11141A
const COL_BTN: u32 = rgb(39, 45, 58);                  // #272D3A
const COL_BTN_PRESS: u32 = rgb(31, 36, 47);            // #1F242F
const COL_BTN_BORDER: u32 = rgb(58, 67, 86);           // #3A4356
const COL_ACCENT: u32 = rgb(222, 91, 51);              // #DE5B33 Rust Orange
const COL_ACCENT_PRESS: u32 = rgb(184, 69, 34);        // #B84522
pub(crate) const COL_TEXT: u32 = rgb(237, 241, 247);   // #EDF1F7
pub(crate) const COL_MUTED: u32 = rgb(140, 151, 171);  // #8C97AB
const COL_DIVIDER: u32 = rgb(42, 49, 64);              // #2A3140

const ID_BTN_OPEN: usize = 101;
const ID_BTN_ADD: usize = 102;
const ID_BTN_ADD_DIR: usize = 103;
const ID_BTN_EXTRACT: usize = 104;
const ID_BTN_TEST: usize = 105;
const ID_COMBO_FMT: usize = 106;
const ID_BTN_MENU: usize = 107;
const ID_LISTVIEW: usize = 108;
const ID_STATUS: usize = 109;
const ID_PROG: usize = 110;
const ID_CTX_EXTRACT_HERE: usize = 201;
const ID_CTX_UNINSTALL_MENU: usize = 202;
const WM_WORKER_DONE: u32 = WM_APP + 1;

enum WorkerMsg {
    Progress(u64, u64, String),
    Listed(PathBuf, Result<Vec<EntryInfo>, String>),
    ActionDone(String, Option<PathBuf>),
}

struct AppState {
    lv: HWND,
    status: HWND,
    prog: HWND,
    combo: HWND,
    font_ui: HFONT,
    font_bold: HFONT,
    br_bg: HBRUSH,
    br_header: HBRUSH,
    marquee: bool,
    cancel: Arc<AtomicBool>,
    current_archive: Option<PathBuf>,
    tx: Sender<WorkerMsg>,
    rx: Receiver<WorkerMsg>,
}

pub(crate) fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

static ORIG_LV_PROC: AtomicUsize = AtomicUsize::new(0);
static LV_HDR_HWND: AtomicUsize = AtomicUsize::new(0);
static HDR_FONT: AtomicUsize = AtomicUsize::new(0);

pub(crate) unsafe fn enable_dark_titlebar(hwnd: HWND) {
    let dark: i32 = 1;
    let hr = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
        &dark as *const i32 as *const _,
        std::mem::size_of::<i32>() as u32,
    );
    if hr != 0 {
        let _ = DwmSetWindowAttribute(
            hwnd,
            19,
            &dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

unsafe extern "system" fn lv_subclass_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NOTIFY && lp != 0 {
        let nm = &*(lp as *const NMHDR);
        if nm.hwndFrom as usize == LV_HDR_HWND.load(Ordering::Relaxed) && nm.code == NM_CUSTOMDRAW {
            let cd = &*(lp as *const NMCUSTOMDRAW);
            match cd.dwDrawStage {
                CDDS_PREPAINT => {
                    let mut full_rc: RECT = std::mem::zeroed();
                    GetClientRect(nm.hwndFrom, &mut full_rc);
                    let br = CreateSolidBrush(COL_HEADER);
                    FillRect(cd.hdc, &full_rc, br);
                    DeleteObject(br);
                    let br_div = CreateSolidBrush(COL_DIVIDER);
                    let bot = RECT { left: full_rc.left, top: full_rc.bottom - 1, right: full_rc.right, bottom: full_rc.bottom };
                    FillRect(cd.hdc, &bot, br_div);
                    DeleteObject(br_div);
                    return CDRF_NOTIFYITEMDRAW as LRESULT;
                }
                CDDS_ITEMPREPAINT => {
                    let br = CreateSolidBrush(COL_HEADER);
                    FillRect(cd.hdc, &cd.rc, br);
                    DeleteObject(br);
                    let br_div = CreateSolidBrush(COL_DIVIDER);
                    let bot = RECT { left: cd.rc.left, top: cd.rc.bottom - 1, right: cd.rc.right, bottom: cd.rc.bottom };
                    let sep = RECT { left: cd.rc.right - 1, top: cd.rc.top + 5, right: cd.rc.right, bottom: cd.rc.bottom - 5 };
                    FillRect(cd.hdc, &bot, br_div);
                    FillRect(cd.hdc, &sep, br_div);
                    DeleteObject(br_div);

                    let mut buf = [0u16; 128];
                    let mut hdi: HDITEMW = std::mem::zeroed();
                    hdi.mask = HDI_TEXT | HDI_FORMAT;
                    hdi.pszText = buf.as_mut_ptr();
                    hdi.cchTextMax = buf.len() as i32;
                    if SendMessageW(nm.hwndFrom, HDM_GETITEMW, cd.dwItemSpec, &mut hdi as *mut _ as LPARAM) != 0 {
                        let len = buf.iter().position(|&c| c == 0).unwrap_or(0) as i32;
                        let font = HDR_FONT.load(Ordering::Relaxed) as HFONT;
                        let old_f = if !font.is_null() { SelectObject(cd.hdc, font) } else { null_mut() };
                        SetBkMode(cd.hdc, TRANSPARENT as i32);
                        SetTextColor(cd.hdc, COL_MUTED);
                        let mut trc = RECT {
                            left: cd.rc.left + 8,
                            top: cd.rc.top,
                            right: cd.rc.right - 8,
                            bottom: cd.rc.bottom,
                        };
                        let align = if (hdi.fmt & HDF_RIGHT) != 0 { DT_RIGHT } else { DT_LEFT };
                        DrawTextW(cd.hdc, buf.as_ptr(), len, &mut trc, align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                        if !old_f.is_null() { SelectObject(cd.hdc, old_f); }
                    }
                    return CDRF_SKIPDEFAULT as LRESULT;
                }
                _ => {}
            }
        }
    }
    let orig = ORIG_LV_PROC.load(Ordering::Relaxed);
    if orig != 0 {
        let proc_fn: WNDPROC = std::mem::transmute::<usize, WNDPROC>(orig);
        CallWindowProcW(proc_fn, hwnd, msg, wp, lp)
    } else {
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

unsafe fn layout_children(hwnd: HWND, st: &AppState) {
    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rc);
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    let lv_w = (w - 24).max(120);
    let lv_h = (h - 106).max(100);
    MoveWindow(st.lv, 12, 66, lv_w, lv_h, 1);
    let prog_w = 180;
    let foot_y = (h - 32).max(60);
    MoveWindow(st.status, 8, foot_y + 4, (w - prog_w - 28).max(120), 24, 1);
    MoveWindow(st.prog, (w - prog_w - 12).max(130), foot_y + 7, prog_w, 18, 1);
    let name_w = (lv_w - 390).max(200);
    SendMessageW(st.lv, LVM_SETCOLUMNWIDTH, 0, name_w as LPARAM);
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
    let w = to_wide(&format!("  {text}"));
    SetWindowTextW(hwnd_status, w.as_ptr());
}

unsafe fn show_prog(st: &mut AppState, visible: bool) {
    if visible {
        SendMessageW(st.prog, PBM_SETPOS, 0, 0);
        ShowWindow(st.prog, SW_SHOW);
    } else {
        if st.marquee {
            st.marquee = false;
            SendMessageW(st.prog, PBM_SETMARQUEE, 0, 0);
        }
        ShowWindow(st.prog, SW_HIDE);
    }
}

unsafe fn draw_modern_button(dis: &DRAWITEMSTRUCT, font: HFONT, font_bold: HFONT) {
    let hdc = dis.hDC;
    let rc = dis.rcItem;
    let is_primary = dis.CtlID as usize == ID_BTN_EXTRACT;
    let pressed = (dis.itemState & ODS_SELECTED) != 0;

    let br_hdr = CreateSolidBrush(COL_HEADER);
    FillRect(hdc, &rc, br_hdr);
    DeleteObject(br_hdr);

    let (fill_col, border_col) = if is_primary {
        (if pressed { COL_ACCENT_PRESS } else { COL_ACCENT }, COL_ACCENT)
    } else {
        (if pressed { COL_BTN_PRESS } else { COL_BTN }, COL_BTN_BORDER)
    };

    let br = CreateSolidBrush(fill_col);
    let pen = CreatePen(PS_SOLID, 1, border_col);
    let old_br = SelectObject(hdc, br);
    let old_pen = SelectObject(hdc, pen);
    RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, 10, 10);
    SelectObject(hdc, old_br);
    SelectObject(hdc, old_pen);
    DeleteObject(br);
    DeleteObject(pen);

    let mut text = [0u16; 64];
    let len = GetWindowTextW(dis.hwndItem, text.as_mut_ptr(), text.len() as i32);
    if len > 0 {
        let old_f = SelectObject(hdc, if is_primary { font_bold } else { font });
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, COL_TEXT);
        let mut trc = rc;
        DrawTextW(hdc, text.as_ptr(), len, &mut trc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        SelectObject(hdc, old_f);
    }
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

fn make_progress_cb(tx: Sender<WorkerMsg>, hwnd_val: isize, cancel: Arc<AtomicBool>) -> impl FnMut(u64, u64, &str) -> bool {
    let mut last = Instant::now() - Duration::from_millis(100);
    move |done: u64, total: u64, name: &str| -> bool {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        if last.elapsed() >= Duration::from_millis(30) || (total > 0 && done >= total) {
            last = Instant::now();
            let _ = tx.send(WorkerMsg::Progress(done, total, name.to_string()));
            unsafe { PostMessageW(hwnd_val as HWND, WM_WORKER_DONE, 0, 0); }
        }
        true
    }
}

unsafe fn spawn_open(hwnd: HWND, st: &mut AppState, path: PathBuf) {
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

unsafe fn spawn_pack(hwnd: HWND, st: &mut AppState, inputs: Vec<PathBuf>) {
    let s = tr();
    let ext = selected_ext(st.combo);
    let Some(out_arch) = pick_save_archive(hwnd, ext) else { return; };
    st.cancel.store(false, Ordering::Relaxed);
    set_status(st.status, &format!("{} {} ...", s.status_packing, out_arch.display()));
    show_prog(st, true);
    let tx = st.tx.clone();
    let cancel = st.cancel.clone();
    let hwnd_val = hwnd as isize;
    thread::spawn(move || {
        let mut cb = make_progress_cb(tx.clone(), hwnd_val, cancel);
        let msg = match archive::compress_with_progress(&out_arch, &inputs, false, &mut cb) {
            Ok(res) => (
                format!("{}: {} {} ({} -> {})", s.msg_pack_ok, res.files, s.files_unit, fmt_size(res.orig_bytes), fmt_size(res.packed_bytes)),
                Some(out_arch),
            ),
            Err(e) => (format!("{}: {e}", s.msg_pack_err), None),
        };
        let _ = tx.send(WorkerMsg::ActionDone(msg.0, msg.1));
        unsafe { PostMessageW(hwnd_val as HWND, WM_WORKER_DONE, 0, 0); }
    });
}

unsafe fn spawn_extract(hwnd: HWND, st: &mut AppState, arch: PathBuf, dest: PathBuf) {
    let s = tr();
    st.cancel.store(false, Ordering::Relaxed);
    set_status(st.status, &format!("{} {} ...", s.status_extracting, dest.display()));
    show_prog(st, true);
    let tx = st.tx.clone();
    let cancel = st.cancel.clone();
    let hwnd_val = hwnd as isize;
    thread::spawn(move || {
        let mut cb = make_progress_cb(tx.clone(), hwnd_val, cancel);
        let res = match archive::extract_with_progress(&arch, &dest, false, false, &mut cb) {
            Ok(res) => format!("{}: {} {} ({})", s.msg_extract_ok, res.files, s.files_unit, fmt_size(res.orig_bytes)),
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
        WM_ERASEBKGND if !st_ptr.is_null() => {
            let st = &*st_ptr;
            let hdc = wp as HDC;
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            FillRect(hdc, &rc, st.br_bg);
            let hdr_rc = RECT { left: 0, top: 0, right: rc.right, bottom: 56 };
            FillRect(hdc, &hdr_rc, st.br_header);
            let foot_rc = RECT { left: 0, top: (rc.bottom - 32).max(60), right: rc.right, bottom: rc.bottom };
            FillRect(hdc, &foot_rc, st.br_header);
            let br_div = CreateSolidBrush(COL_DIVIDER);
            let div_rc = RECT { left: 0, top: 56, right: rc.right, bottom: 57 };
            FillRect(hdc, &div_rc, br_div);
            let bdiv_rc = RECT { left: 0, top: (rc.bottom - 33).max(60), right: rc.right, bottom: (rc.bottom - 32).max(61) };
            FillRect(hdc, &bdiv_rc, br_div);
            DeleteObject(br_div);
            1
        }
        WM_DRAWITEM if !st_ptr.is_null() => {
            let st = &*st_ptr;
            let dis = &*(lp as *const DRAWITEMSTRUCT);
            draw_modern_button(dis, st.font_ui, st.font_bold);
            1
        }
        WM_CTLCOLORSTATIC if !st_ptr.is_null() => {
            let st = &*st_ptr;
            let hdc = wp as HDC;
            SetTextColor(hdc, COL_MUTED);
            SetBkColor(hdc, COL_HEADER);
            st.br_header as LRESULT
        }
        WM_SIZE if !st_ptr.is_null() => {
            let st = &*st_ptr;
            layout_children(hwnd, st);
            InvalidateRect(hwnd, null(), 1);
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
                    st.cancel.store(false, Ordering::Relaxed);
                    set_status(st.status, s.status_testing);
                    show_prog(st, true);
                    let tx = st.tx.clone();
                    let cancel = st.cancel.clone();
                    let hwnd_val = hwnd as isize;
                    thread::spawn(move || {
                        let mut cb = make_progress_cb(tx.clone(), hwnd_val, cancel);
                        let res = match archive::extract_with_progress(&arch, Path::new("."), false, true, &mut cb) {
                            Ok(res) => format!("{} ({} {}, {})", s.msg_test_ok, res.files, s.files_unit, fmt_size(res.orig_bytes)),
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
            let st = &mut *st_ptr;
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
                    WorkerMsg::Progress(done, total, name) => {
                        if total > 0 {
                            if st.marquee {
                                st.marquee = false;
                                SendMessageW(st.prog, PBM_SETMARQUEE, 0, 0);
                            }
                            let pos = ((done.min(total) as u128 * 1000) / total as u128) as WPARAM;
                            SendMessageW(st.prog, PBM_SETPOS, pos, 0);
                            set_status(st.status, &format!("{}%  ({} / {})  {}", pos / 10, fmt_size(done), fmt_size(total), name));
                        } else {
                            if !st.marquee {
                                st.marquee = true;
                                let style = GetWindowLongPtrW(st.prog, GWL_STYLE) as u32;
                                SetWindowLongPtrW(st.prog, GWL_STYLE, (style | PBS_MARQUEE) as isize);
                                SendMessageW(st.prog, PBM_SETMARQUEE, 1, 30);
                            }
                            set_status(st.status, &format!("{} {}  {}", s.prog_processed, fmt_size(done), name));
                        }
                    }
                    WorkerMsg::Listed(path, Ok(entries)) => {
                        show_prog(st, false);
                        let tot_o: u64 = entries.iter().map(|e| e.orig_size).sum();
                        let tot_p: u64 = entries.iter().map(|e| e.packed_size).sum();
                        populate_list(st.lv, &entries);
                        let title = to_wide(&format!("ZPack — {}", path.display()));
                        SetWindowTextW(hwnd, title.as_ptr());
                        set_status(
                            st.status,
                            &format!("{} {}   •   {} {}   •   {} {}", entries.len(), s.files_unit, s.orig_label, fmt_size(tot_o), s.packed_label, fmt_size(tot_p)),
                        );
                        st.current_archive = Some(path);
                    }
                    WorkerMsg::Listed(_, Err(e)) => {
                        show_prog(st, false);
                        set_status(st.status, &format!("{}: {e}", s.msg_open_err));
                    }
                    WorkerMsg::ActionDone(msg, reopen) => {
                        show_prog(st, false);
                        set_status(st.status, &msg);
                        if let Some(p) = reopen { spawn_open(hwnd, st, p); }
                    }
                }
            }
            0
        }
        WM_DESTROY => {
            if !st_ptr.is_null() {
                let st = Box::from_raw(st_ptr);
                st.cancel.store(true, Ordering::Relaxed);
                DeleteObject(st.font_ui);
                DeleteObject(st.font_bold);
                DeleteObject(st.br_bg);
                DeleteObject(st.br_header);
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
            dwICC: ICC_LISTVIEW_CLASSES | ICC_PROGRESS_CLASS,
        };
        InitCommonControlsEx(&icc);

        let hinst = GetModuleHandleW(null());
        let cls_name = to_wide("ZPackMainWnd");
        let br_bg = CreateSolidBrush(COL_BG);
        let br_header = CreateSolidBrush(COL_HEADER);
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
            hbrBackground: br_bg,
            lpszMenuName: null(),
            lpszClassName: cls_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let title = to_wide(s.app_title);
        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            920,
            580,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        enable_dark_titlebar(hwnd);
        DragAcceptFiles(hwnd, 1);

        let font_name = to_wide("Segoe UI");
        let font_ui: HFONT = CreateFontW(
            -15, 0, 0, 0, FW_NORMAL as i32, 0, 0, 0, DEFAULT_CHARSET as u32,
            0, 0, 0, (DEFAULT_PITCH | FF_DONTCARE) as u32, font_name.as_ptr(),
        );
        let font_bold: HFONT = CreateFontW(
            -15, 0, 0, 0, FW_SEMIBOLD as i32, 0, 0, 0, DEFAULT_CHARSET as u32,
            0, 0, 0, (DEFAULT_PITCH | FF_DONTCARE) as u32, font_name.as_ptr(),
        );

        let btn_cls = to_wide("BUTTON");
        let buttons = [
            (ID_BTN_EXTRACT, s.btn_extract, 12, 102),
            (ID_BTN_OPEN, s.btn_open, 124, 82),
            (ID_BTN_ADD, s.btn_add_files, 214, 96),
            (ID_BTN_ADD_DIR, s.btn_add_dir, 318, 96),
            (ID_BTN_TEST, s.btn_test, 422, 74),
            (ID_BTN_MENU, s.btn_reg_menu, 614, 124),
        ];
        for (id, label, x, w) in buttons {
            let lw = to_wide(label);
            CreateWindowExW(
                0, btn_cls.as_ptr(), lw.as_ptr(),
                WS_CHILD | WS_VISIBLE | BS_OWNERDRAW as u32,
                x, 12, w, 32, hwnd, id as _, hinst, null(),
            );
        }

        let combo_cls = to_wide("COMBOBOX");
        let combo = CreateWindowExW(
            0, combo_cls.as_ptr(), null(),
            WS_CHILD | WS_VISIBLE | CBS_DROPDOWNLIST as u32,
            506, 15, 98, 160, hwnd, ID_COMBO_FMT as _, hinst, null(),
        );
        SendMessageW(combo, WM_SETFONT, font_ui as WPARAM, 1);
        let dark_cfd = to_wide("DarkMode_CFD");
        SetWindowTheme(combo, dark_cfd.as_ptr(), null());
        for fmt in ["ZIP", "7Z", "TAR.GZ", "TAR", "ZPK"] {
            let fw = to_wide(fmt);
            SendMessageW(combo, CB_ADDSTRING, 0, fw.as_ptr() as LPARAM);
        }
        SendMessageW(combo, CB_SETCURSEL, 0, 0);

        let lv = CreateWindowExW(
            0,
            WC_LISTVIEWW,
            null(),
            WS_CHILD | WS_VISIBLE | LVS_REPORT | LVS_SHOWSELALWAYS,
            12, 66, 880, 444, hwnd, ID_LISTVIEW as _, hinst, null(),
        );
        SendMessageW(lv, WM_SETFONT, font_ui as WPARAM, 1);
        let dark_exp = to_wide("DarkMode_Explorer");
        SetWindowTheme(lv, dark_exp.as_ptr(), null());
        SendMessageW(lv, LVM_SETBKCOLOR, 0, COL_LIST as LPARAM);
        SendMessageW(lv, LVM_SETTEXTBKCOLOR, 0, COL_LIST as LPARAM);
        SendMessageW(lv, LVM_SETTEXTCOLOR, 0, COL_TEXT as LPARAM);
        SendMessageW(
            lv,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            0,
            (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as LPARAM,
        );
        let cols = [
            (s.col_name, 480, LVCFMT_LEFT),
            (s.col_orig, 100, LVCFMT_RIGHT),
            (s.col_packed, 100, LVCFMT_RIGHT),
            (s.col_ratio, 82, LVCFMT_RIGHT),
            (s.col_crc, 96, LVCFMT_LEFT),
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

        let hdr = SendMessageW(lv, LVM_GETHEADER, 0, 0) as HWND;
        if !hdr.is_null() {
            LV_HDR_HWND.store(hdr as usize, Ordering::Relaxed);
            HDR_FONT.store(font_bold as usize, Ordering::Relaxed);
            let orig = SetWindowLongPtrW(lv, GWLP_WNDPROC, lv_subclass_proc as *const () as usize as isize);
            ORIG_LV_PROC.store(orig as usize, Ordering::Relaxed);
        }

        let st_cls = to_wide("STATIC");
        let status = CreateWindowExW(
            0,
            st_cls.as_ptr(),
            null(),
            WS_CHILD | WS_VISIBLE | 0x0200 | 0x000C | 0x8000,
            8, 500, 700, 24, hwnd, ID_STATUS as _, hinst, null(),
        );
        SendMessageW(status, WM_SETFONT, font_ui as WPARAM, 1);
        set_status(status, s.status_ready);

        let prog = CreateWindowExW(
            0,
            PROGRESS_CLASSW,
            null(),
            WS_CHILD | PBS_SMOOTH,
            720, 503, 180, 18, hwnd, ID_PROG as _, hinst, null(),
        );
        SendMessageW(prog, PBM_SETRANGE32, 0, 1000);

        let (tx, rx) = mpsc::channel();
        let state = Box::new(AppState {
            lv, status, prog, combo, font_ui, font_bold, br_bg, br_header,
            marquee: false, cancel: Arc::new(AtomicBool::new(false)),
            current_archive: None, tx, rx,
        });
        let st_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, st_ptr as isize);
        layout_children(hwnd, &*st_ptr);
        ShowWindow(hwnd, SW_SHOW);
        SetWindowPos(hwnd, null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
        UpdateWindow(hwnd);

        if let Some(p) = initial {
            spawn_open(hwnd, &mut *st_ptr, p);
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        std::process::exit(0);
    }
}
