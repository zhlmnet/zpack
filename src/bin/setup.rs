#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![allow(unsafe_op_in_unsafe_fn)]

#[path = "../i18n.rs"]
mod i18n;

#[cfg(not(windows))]
fn main() {
    let _ = i18n::tr();
    eprintln!("zpack-setup is a Windows-only installer.");
}

#[cfg(windows)]
fn main() {
    win_setup::run();
}

#[cfg(windows)]
mod win_setup {
    use std::env;
    use std::ffi::OsStr;
    use std::fs;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO,
    };

    use crate::i18n::tr;

    const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    const ZPACK_EXE: &[u8] = include_bytes!("../../target/release/zpack.exe");

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    unsafe fn msg(title: &str, text: &str, flags: u32) -> i32 {
        let t = to_wide(title);
        let m = to_wide(text);
        MessageBoxW(null_mut(), m.as_ptr(), t.as_ptr(), flags)
    }

    unsafe fn set_reg_sz(subkey: &str, name: &str, val: &str) -> io::Result<()> {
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
        let nw = to_wide(name);
        let vw = to_wide(val);
        let rc2 = RegSetValueExW(
            hkey,
            nw.as_ptr(),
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

    fn create_shortcut(lnk: &Path, target: &Path) {
        let script = format!(
            "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.WorkingDirectory='{}';$s.Save()",
            lnk.display().to_string().replace('\'', "''"),
            target.display().to_string().replace('\'', "''"),
            target.parent().unwrap_or(target).display().to_string().replace('\'', "''"),
        );
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }

    fn install() -> io::Result<PathBuf> {
        let base = env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("C:\\ZPack"));
        let install_dir = base.join("ZPack");
        fs::create_dir_all(&install_dir)?;

        let exe_path = install_dir.join("zpack.exe");
        fs::write(&exe_path, ZPACK_EXE)?;

        let _ = Command::new(&exe_path)
            .arg("--install-menu")
            .creation_flags(CREATE_NO_WINDOW)
            .status()?;

        let uninst_key = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\ZPack";
        let exe_str = exe_path.to_string_lossy();
        unsafe {
            set_reg_sz(uninst_key, "DisplayName", &format!("ZPack {APP_VERSION}"))?;
            set_reg_sz(uninst_key, "DisplayVersion", APP_VERSION)?;
            set_reg_sz(uninst_key, "Publisher", "ZPack")?;
            set_reg_sz(uninst_key, "InstallLocation", &install_dir.to_string_lossy())?;
            set_reg_sz(uninst_key, "DisplayIcon", &format!("{exe_str},0"))?;
            set_reg_sz(uninst_key, "UninstallString", &format!("\"{exe_str}\" --uninstall"))?;
        }

        if let Ok(appdata) = env::var("APPDATA") {
            let start_lnk = PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\ZPack.lnk");
            create_shortcut(&start_lnk, &exe_path);
        }
        if let Ok(profile) = env::var("USERPROFILE") {
            let desk_lnk = PathBuf::from(profile).join("Desktop\\ZPack.lnk");
            create_shortcut(&desk_lnk, &exe_path);
        }

        Ok(exe_path)
    }

    pub fn run() {
        let s = tr();
        let prompt = format!("{}{APP_VERSION}{}", s.setup_prompt_a, s.setup_prompt_b);
        unsafe {
            if msg(s.setup_title, &prompt, MB_YESNO | MB_ICONQUESTION) != IDYES {
                return;
            }
            match install() {
                Ok(exe) => {
                    let done = format!("{}{}{}", s.setup_done_a, exe.display(), s.setup_done_b);
                    if msg(s.setup_done_title, &done, MB_YESNO | MB_ICONINFORMATION) == IDYES {
                        let _ = Command::new(&exe).spawn();
                    }
                }
                Err(e) => {
                    msg(s.setup_err_title, &format!("{}{e}", s.setup_err_prefix), MB_OK | MB_ICONERROR);
                }
            }
        }
    }
}
