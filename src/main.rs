#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod archive;
mod nrar;
#[cfg(windows)]
mod gui_win32;
#[cfg(windows)]
mod win_menu;

use std::env;
use std::path::{Path, PathBuf};
use std::process;

fn usage() -> ! {
    eprintln!(
        "newrar - ultra-light multi-format archiver (ZIP / 7Z / TAR.GZ / TAR / NRAR)\n\
         Usage:\n  \
           newrar a [-m0|-m1] <archive> <files/dirs...>\n  \
           newrar x <archive> [dest_dir]\n  \
           newrar e <archive> [dest_dir]\n  \
           newrar l <archive>\n  \
           newrar t <archive>\n  \
           newrar --install-menu | --uninstall-menu   (Windows Explorer context menu)"
    );
    process::exit(1);
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();

    #[cfg(windows)]
    {
        if args.is_empty() {
            gui_win32::run(None);
            return;
        }
        if args[0] == "--install-menu" {
            let _ = win_menu::install_context_menu();
            return;
        }
        if args[0] == "--uninstall-menu" {
            let _ = win_menu::uninstall_context_menu();
            return;
        }
        if args[0] == "--uninstall" {
            win_menu::uninstall_app();
            return;
        }
        if args[0].starts_with("--ctx-") && args.len() >= 2 {
            win_menu::handle_ctx_action(&args[0], Path::new(&args[1]));
            return;
        }
        if args.len() == 1 && !matches!(args[0].as_str(), "a" | "x" | "e" | "l" | "t" | "-h" | "--help") {
            gui_win32::run(Some(PathBuf::from(&args[0])));
            return;
        }
    }

    if args.len() < 2 {
        usage();
    }

    let res: std::io::Result<()> = match args[0].as_str() {
        "a" => {
            let mut store = false;
            let mut idx = 1;
            if args.get(idx).map(String::as_str) == Some("-m0") {
                store = true;
                idx += 1;
            } else if args.get(idx).map(String::as_str) == Some("-m1") {
                idx += 1;
            }
            if args.len() < idx + 2 {
                usage();
            }
            let inputs: Vec<PathBuf> = args[idx + 1..].iter().map(PathBuf::from).collect();
            let st = archive::compress(Path::new(&args[idx]), &inputs, store);
            st.map(|s| {
                let pct = if s.orig_bytes == 0 { 100.0 } else { s.packed_bytes as f64 * 100.0 / s.orig_bytes as f64 };
                println!("Packed {} files: {} -> {} bytes ({:.1}%)", s.files, s.orig_bytes, s.packed_bytes, pct);
            })
        }
        "x" => {
            let dest = Path::new(args.get(2).map(String::as_str).unwrap_or("."));
            archive::extract(Path::new(&args[1]), dest, false, false)
                .map(|s| println!("Extracted {} files ({} bytes).", s.files, s.orig_bytes))
        }
        "e" => {
            let dest = Path::new(args.get(2).map(String::as_str).unwrap_or("."));
            archive::extract(Path::new(&args[1]), dest, true, false)
                .map(|s| println!("Extracted {} files flat ({} bytes).", s.files, s.orig_bytes))
        }
        "l" => archive::list(Path::new(&args[1])).map(|entries| {
            println!("{:>10} {:>10} {:>6} {:>8}  {}", "Size", "Packed", "Ratio", "CRC32", "Name");
            let (mut tot_o, mut tot_p) = (0u64, 0u64);
            for e in &entries {
                let pct = if e.orig_size == 0 || e.packed_size == 0 {
                    "   -  ".to_string()
                } else {
                    format!("{:5.1}%", e.packed_size as f64 * 100.0 / e.orig_size as f64)
                };
                let crc = e.crc32.map(|c| format!("{c:08x}")).unwrap_or_else(|| "--------".into());
                println!("{:>10} {:>10} {} {}  {}", e.orig_size, e.packed_size, pct, crc, e.name);
                tot_o += e.orig_size;
                tot_p += e.packed_size;
            }
            println!("Total: {} files, {} -> {} bytes", entries.len(), tot_o, tot_p);
        }),
        "t" => archive::extract(Path::new(&args[1]), Path::new("."), false, true)
            .map(|s| println!("Verified {} files ({} bytes).", s.files, s.orig_bytes)),
        _ => usage(),
    };

    if let Err(e) = res {
        eprintln!("Error: {e}");
        process::exit(1);
    }
}
