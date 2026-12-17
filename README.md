# ZPack

**Ultra-fast, lightweight, multi-format archive manager written in pure Rust.**
Zero C/C++ dependencies · Multi-core acceleration · Adaptive RAM scaling · Native Windows dark UI

[English](README.md) · [简体中文](README.zh-CN.md)

`Rust Edition 2024` · `Windows | macOS | Linux` · `Pure Rust (Zero C/C++)` · `MIT License`

## Overview

**ZPack** is a modern, trademark-free archive manager built from the ground up in pure Rust. Designed for speed, low overhead, and a clean native desktop experience on Windows, ZPack combines a native Win32 dark-mode GUI, flat Explorer context-menu integration, a standalone single-file installer, and a cross-platform CLI.

> **Authorship Note:** This program was designed and written by **Gemini (Google)** in collaboration with the project owner.

## Key Features

### Multi-Format Engine (Pure Rust, Zero C/C++ Build Dependencies)
| Format | Compress | Extract | List / Verify | Highlights |
| :--- | :---: | :---: | :---: | :--- |
| **`.zip`** | Yes | Yes | Yes | Parallel batched compression (`raw_copy_file`), multi-core extraction, SIMD `zlib-rs` backend |
| **`.7z`** | Yes | Yes | Yes | `sevenz-rust2` + `lzma-rust2` SIMD/asm optimization, multi-block parallel decoding, multi-threaded LZMA2 (`LZMA`, `LZMA2`, `BZip2`, `Deflate`, `PPMd`) |
| **`.tar.gz` / `.tgz`** | Yes | Yes | Yes | Parallel RFC 1952 multi-member gzip writer (`pigz`-style), SIMD `zlib-rs` decompression |
| **`.tar`** | Yes | Yes | Yes | Streaming buffered tar archive support |
| **`.zpk`** | Yes | Yes | Yes | Custom high-throughput chunked format with parallel LZ-style block compression & CRC32 integrity checks |

### Multi-Core Acceleration & Adaptive Memory Scaling
ZPack inspects real-time available physical RAM (`GlobalMemoryStatusEx` on Windows, `/proc/meminfo` on Linux) at the start of every operation and automatically tunes thread counts, I/O buffers, and parallel batch limits:

| Available Physical RAM | Thread Cap | I/O Buffer | ZIP Parallel Max File / Batch | TAR.GZ Block | ZPK Batch |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **High (≥ 8 GB free)** | Up to 32 cores | 1 MiB | 128 MiB / 512 MiB | 2 MiB | `threads × 4` |
| **Medium (2–8 GB free)** | Up to 16 cores | 256 KiB | 32 MiB / 128 MiB | 512 KiB | `threads × 2` |
| **Low (< 2 GB free)** | Up to 4 cores | 64 KiB | 4 MiB / 16 MiB | 128 KiB | `threads × 1` |

- Files exceeding the ZIP parallel file threshold automatically stream directly to disk without loading the full file into memory.
- ZPK worker threads reuse per-thread hash tables and compression buffers to keep peak memory predictable.

### Modern Native Windows GUI & Explorer Integration
- **Carbon Dark Rust Theme**: Native Win32 GUI with Common Controls v6, PerMonitorV2 HiDPI support, Windows 10/11 dark titlebar, custom-drawn dark `SysHeader32` list view, Rust Orange (`#DE5B33`) primary action button, and inline footer progress bar.
- **Flat Right-Click Context Menu**: Clean top-level Explorer menu items (`ZPack: Extract Here`, `ZPack: Extract to Folder...`, `ZPack: Compress to .zip/.7z/.zpk`, etc.) with no nested submenus.
- **Smart "Extract Here"**: Automatically creates an archive-named subfolder when an archive contains multiple files without a single wrapping root directory.
- **File Icon Association**: Registers `ZPack.Archive` icons for `.zip`, `.7z`, `.tar.gz`, `.tgz`, `.tar`, and `.zpk` and notifies Windows Explorer immediately via `SHChangeNotify`.
- **Instant Cancel & File Handle Release**: Stopping a compression or extraction cleans up partial files and newly created folders, and exits cleanly within 400 ms so Windows releases file locks immediately without leaving undeletable files behind.
- **Built-in Multi-Language UI**: Automatically detects system language — **Simplified Chinese**, **Traditional Chinese**, **Japanese**, and **English** — across both `zpack.exe` and the standalone installer.
- **Single-File Rust Installer**: `zpack-setup.exe` embeds `zpack.exe`, installs to `%LocalAppData%\ZPack`, registers context menus & file icons, and adds an entry to Windows Apps & Features (Inno Setup script also included).

## Performance Snapshot

Measured on a 10-core Apple M1 Max (`--release`, 95.4 MiB / 41 files mixed text/log dataset, byte-verified with `diff -rq`), comparing ZPack's initial single-threaded engine vs. the current multi-core + `sevenz-rust2` + `zlib-rs` build:

| Operation | Before | After | Speedup |
| :--- | :--- | :--- | :--- |
| **`.7z` Extract (multi-block)** | 1.023s | **0.094s** | **10.87×** |
| **`.7z` Extract (MT LZMA2)** | 0.784s | **0.103s** | **7.60×** |
| **`.7z` Compress** | 39.394s | **18.759s** | **2.10×** |
| **`.zip` Extract** | 0.171s | **0.036s** | **4.74×** |
| **`.zip` Compress** | 2.088s | **0.158s** | **13.2×** |
| **`.tar.gz` Compress** | 0.228s | **0.061s** | **3.74×** |

## Installation

### Windows (Recommended)
1. Download `ZPack-Setup-0.2.0.exe` from the **Releases** page.
2. Run the installer — no administrator privileges required (installs per-user to `%LocalAppData%\ZPack`).
3. Right-click any supported archive or folder in Windows Explorer, or launch **ZPack** from the Start Menu.

### Build from Source

Requires Rust (Edition 2024, Rust 1.85+). No C/C++ toolchain is needed.

**Windows (GUI + Standalone Installer):**
```powershell
git clone https://github.com/zhlmnet/zpack
cd zpack
.\build_installer.ps1
# Output: dist\ZPack-Setup-0.2.0.exe
```

**macOS / Linux (CLI):**
```bash
git clone https://github.com/zhlmnet/zpack
cd zpack
cargo build --release --bin zpack
# Output: target/release/zpack
```

## CLI Usage

```bash
# Compress files or directories (format auto-detected from extension)
zpack a archive.zip file1.txt folder/
zpack a archive.7z folder/
zpack a archive.tar.gz folder/
zpack a archive.zpk folder/
zpack a -m0 store_only.zip folder/   # Store without compression

# Extract archive (preserving directory structure)
zpack x archive.7z [dest_dir]

# Extract flat (all files into dest_dir without subdirectories)
zpack e archive.zip [dest_dir]

# List archive contents (size, packed size, ratio, CRC32)
zpack l archive.zip

# Test archive integrity without writing files
zpack t archive.7z

# Windows Explorer integration (Windows only)
zpack --install-menu
zpack --uninstall-menu
zpack --uninstall
```

## Project Structure

```text
├── Cargo.toml               # Pure Rust dependencies & LTO release profile
├── build.rs                 # Windows icon & HiDPI manifest embedding
├── build_installer.ps1      # One-click Windows release & installer build script
├── assets/
│   ├── zpack.ico            # Application & archive file icon
│   └── zpack.manifest       # Common Controls v6 + PerMonitorV2 HiDPI manifest
├── installer/
│   └── zpack.iss            # Optional Inno Setup installer script
└── src/
    ├── main.rs              # CLI & Windows GUI/context-menu entry point
    ├── archive.rs           # Multi-format engine, adaptive MemBudget, multi-core ZIP/7Z/TAR.GZ
    ├── zpk.rs               # Custom parallel chunked .zpk format
    ├── i18n.rs              # System-language localization (zh-CN, zh-TW, ja, en)
    ├── gui_win32.rs         # Native Win32 Carbon Dark GUI
    ├── win_menu.rs          # Explorer context menu, icon registration & progress dialog
    └── bin/
        └── setup.rs         # Standalone single-file Rust installer
```

## Credits

- **AI Author:** Written and architected by **Gemini (Google)**.
- **Core Pure-Rust Crates:** `sevenz-rust2`, `lzma-rust2`, `zip`, `flate2` (`zlib-rs`), `tar`, `windows-sys`.

## License

This project is licensed under the [MIT License](LICENSE).
