#![cfg(windows)]
#![allow(unsafe_op_in_unsafe_fn)]

use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};

use crate::archive;
use crate::gui_win32::{msg_box, pick_folder, pick_save_archive, to_wide};

const ARCHIVE_EXTS: &[&str] = &[".zip", ".7z", ".tar", ".gz", ".tgz", ".nrar"];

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

/// Registers WinRAR-style cascading context menus in HKCU (no admin/UAC required, zero resident DLL).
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

fn stem_for_archive(p: &Path) -> String {
    let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "archive".into());
    if name.to_ascii_lowercase().ends_with(".tar.gz") {
        name[..name.len() - 7].to_string()
    } else {
        p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(name)
    }
}

pub fn handle_ctx_action(action: &str, target: &Path) {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let stem = stem_for_archive(target);

    let res: Result<Option<String>, String> = match action {
        "--ctx-pack-zip" => {
            let out = parent.join(format!("{stem}.zip"));
            archive::compress(&out, &[target.to_path_buf()], false)
                .map(|_| None)
                .map_err(|e| format!("压缩失败：{e}"))
        }
        "--ctx-pack-7z" => {
            let out = parent.join(format!("{stem}.7z"));
            archive::compress(&out, &[target.to_path_buf()], false)
                .map(|_| None)
                .map_err(|e| format!("压缩失败：{e}"))
        }
        "--ctx-pack-nrar" => {
            let out = parent.join(format!("{stem}.nrar"));
            archive::compress(&out, &[target.to_path_buf()], false)
                .map(|_| None)
                .map_err(|e| format!("压缩失败：{e}"))
        }
        "--ctx-pack-ask" => unsafe {
            if let Some(out) = pick_save_archive(null_mut(), "zip") {
                archive::compress(&out, &[target.to_path_buf()], false)
                    .map(|_| None)
                    .map_err(|e| format!("压缩失败：{e}"))
            } else {
                Ok(None)
            }
        },
        "--ctx-extract-here" => archive::extract(target, parent, false, false)
            .map(|_| None)
            .map_err(|e| format!("解压失败：{e}")),
        "--ctx-extract-sub" => {
            let dest: PathBuf = parent.join(&stem);
            archive::extract(target, &dest, false, false)
                .map(|_| None)
                .map_err(|e| format!("解压失败：{e}"))
        }
        "--ctx-extract-ask" => unsafe {
            if let Some(dest) = pick_folder(null_mut(), "选择解压目标文件夹") {
                archive::extract(target, &dest, false, false)
                    .map(|_| None)
                    .map_err(|e| format!("解压失败：{e}"))
            } else {
                Ok(None)
            }
        },
        "--ctx-test" => archive::extract(target, Path::new("."), false, true)
            .map(|s| Some(format!("校验通过：共 {} 个文件完整无损（{} 字节）", s.files, s.orig_bytes)))
            .map_err(|e| format!("校验失败：{e}")),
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
