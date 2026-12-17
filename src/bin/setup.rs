#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![allow(unsafe_op_in_unsafe_fn)]

#[cfg(not(windows))]
fn main() {
    eprintln!("newrar-setup is a Windows-only installer.");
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

    const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    const NEWRAR_EXE: &[u8] = include_bytes!("../../target/release/newrar.exe");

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
            .unwrap_or_else(|_| PathBuf::from("C:\\NewRAR"));
        let install_dir = base.join("NewRAR");
        fs::create_dir_all(&install_dir)?;

        let exe_path = install_dir.join("newrar.exe");
        fs::write(&exe_path, NEWRAR_EXE)?;

        // Register Explorer right-click context menu
        let _ = Command::new(&exe_path)
            .arg("--install-menu")
            .creation_flags(CREATE_NO_WINDOW)
            .status()?;

        // Register in Windows Add/Remove Programs (HKCU, no UAC needed)
        let uninst_key = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\NewRAR";
        let exe_str = exe_path.to_string_lossy();
        unsafe {
            set_reg_sz(uninst_key, "DisplayName", &format!("NewRAR {APP_VERSION}"))?;
            set_reg_sz(uninst_key, "DisplayVersion", APP_VERSION)?;
            set_reg_sz(uninst_key, "Publisher", "NewRAR")?;
            set_reg_sz(uninst_key, "InstallLocation", &install_dir.to_string_lossy())?;
            set_reg_sz(uninst_key, "DisplayIcon", &format!("{exe_str},0"))?;
            set_reg_sz(uninst_key, "UninstallString", &format!("\"{exe_str}\" --uninstall"))?;
        }

        // Start Menu & Desktop shortcuts
        if let Ok(appdata) = env::var("APPDATA") {
            let start_lnk = PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\NewRAR.lnk");
            create_shortcut(&start_lnk, &exe_path);
        }
        if let Ok(profile) = env::var("USERPROFILE") {
            let desk_lnk = PathBuf::from(profile).join("Desktop\\NewRAR.lnk");
            create_shortcut(&desk_lnk, &exe_path);
        }

        Ok(exe_path)
    }

    pub fn run() {
        let prompt = format!(
            "即将安装 NewRAR v{APP_VERSION}（极速低内存归档管理器）：\n\n\
             • 安装路径：%LOCALAPPDATA%\\NewRAR\n\
             • 自动注册资源管理器 WinRAR 风格右键菜单\n\
             • 创建开始菜单与桌面快捷方式，支持系统设置一键卸载\n\n\
             是否立即安装？"
        );
        unsafe {
            if msg("NewRAR 安装向导", &prompt, MB_YESNO | MB_ICONQUESTION) != IDYES {
                return;
            }
            match install() {
                Ok(exe) => {
                    let done = format!(
                        "安装完成！\n\n已安装到：{}\n资源管理器右键菜单已生效。\n\n是否立即启动 NewRAR？",
                        exe.display()
                    );
                    if msg("NewRAR 安装完成", &done, MB_YESNO | MB_ICONINFORMATION) == IDYES {
                        let _ = Command::new(&exe).spawn();
                    }
                }
                Err(e) => {
                    msg("NewRAR 安装失败", &format!("安装出错：{e}"), MB_OK | MB_ICONERROR);
                }
            }
        }
    }
}
