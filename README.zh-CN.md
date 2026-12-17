# ZPack

**纯 Rust 编写的超轻量、多核高速全格式归档管理器**
零 C/C++ 编译依赖 · 多核并行加速 · 内存自适应调度 · 原生 Windows 暗黑界面

[English](README.md) · [简体中文](README.zh-CN.md)

`Rust Edition 2024` · `Windows | macOS | Linux` · `Pure Rust (Zero C/C++)` · `MIT License`

## 简介

**ZPack** 是一款从零使用纯 Rust 编写、无商标风险的现代化归档压缩管理工具。它以极致速度、低资源占用和清爽的原生桌面体验为核心目标，在 Windows 上提供原生 Win32 暗黑主题 GUI、平铺式资源管理器右键菜单与单文件安装包，同时在 Windows / macOS / Linux 上提供跨平台命令行工具。

> **署名声明：** 本程序由 **Gemini（Google）** 协助项目作者完成架构设计与代码编写。

## 核心特性

### 全格式纯 Rust 引擎（零 C/C++ 编译依赖）
| 格式 | 压缩 | 解压 | 列表 / 校验 | 技术亮点 |
| :--- | :---: | :---: | :---: | :--- |
| **`.zip`** | 支持 | 支持 | 支持 | 批次并行压缩（`raw_copy_file`）、多核并行解压、纯 Rust SIMD `zlib-rs` 后端 |
| **`.7z`** | 支持 | 支持 | 支持 | `sevenz-rust2` + `lzma-rust2` 汇编/SIMD 优化、多块并行解码、多线程 LZMA2（支持 `LZMA`/`LZMA2`/`BZip2`/`Deflate`/`PPMd`） |
| **`.tar.gz` / `.tgz`** | 支持 | 支持 | 支持 | RFC 1952 多成员并行分块 gzip 压缩（`pigz` 风格）、`zlib-rs` 高速解压 |
| **`.tar`** | 支持 | 支持 | 支持 | 大缓冲流式打包与解包 |
| **`.zpk`** | 支持 | 支持 | 支持 | 自研高吞吐并行分块归档格式，支持多核 LZ 块压缩与 CRC32 完整性校验 |

### 多核加速与系统内存自适应调度
ZPack 在每次压缩或解压启动时实时检测系统当前可用物理内存（Windows 调用 `GlobalMemoryStatusEx`，Linux 读取 `/proc/meminfo`），自动选择并发核数、I/O 缓冲与批次上限：

| 系统实时可用内存 | 并发线程上限 | I/O 缓冲 | ZIP 并行单文件 / 批次上限 | TAR.GZ 并行块 | ZPK 批大小 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **大内存（≥ 8 GB）** | 最高 32 核 | 1 MiB | 128 MiB / 512 MiB | 2 MiB | `线程数 × 4` |
| **中内存（2–8 GB）** | 最高 16 核 | 256 KiB | 32 MiB / 128 MiB | 512 KiB | `线程数 × 2` |
| **低内存（< 2 GB）** | 最高 4 核 | 64 KiB | 4 MiB / 16 MiB | 128 KiB | `线程数 × 1` |

- 超过 ZIP 并行单文件阈值的大文件会自动切换流式压缩，避免整文件读入内存。
- ZPK 每个工作线程复用独立的哈希表与压缩缓冲区，并发峰值内存可控。

### 现代化原生 Windows 界面与系统集成
- **Carbon Dark Rust 主题**：原生 Win32 界面，集成 Common Controls v6 与 PerMonitorV2 高分屏适配、Win10/11 暗黑标题栏、自绘深色列表表头（`SysHeader32`）、Rust 橙（`#DE5B33`）主操作按钮及底部内嵌进度条。
- **平铺式右键菜单**：拒绝繁琐的二级折叠菜单，在 Windows 资源管理器右键直接展示顶层 `ZPack` 快捷操作（解压到当前文件夹、解压到指定目录、压缩为 `.zip`/`.7z`/`.zpk` 等）。
- **智能“解压到当前文件夹”**：当压缩包内包含多个散落文件且没有统一根目录时，自动创建以压缩包命名的子文件夹，防止文件铺满桌面或当前目录。
- **支持格式图标注册**：为 `.zip`、`.7z`、`.tar.gz`、`.tgz`、`.tar`、`.zpk` 注册 `ZPack.Archive` 专属图标，并通过 `SHChangeNotify` 立即刷新资源管理器缓存。
- **秒级取消与句柄即时释放**：中途取消压缩/解压时自动清理半成品文件及新建的空目录，并在 400ms 优雅超时后主动释放进程，彻底杜绝“取消后文件被占用删不掉”的问题。
- **多语言自适应**：自动识别操作系统语言，完整支持**简体中文、繁体中文、日语、英语**（主程序与安装器同步适配）。
- **单文件 Rust 安装器**：`zpack-setup.exe` 内嵌 `zpack.exe`，免管理员权限安装至 `%LocalAppData%\ZPack`，自动完成右键菜单、图标关联与系统“应用和功能”卸载项注册（另附 Inno Setup 脚本）。

## 性能实测

测试环境：Apple M1 Max 10 核（`--release`），测试集 95.4 MiB / 41 个混合文本与日志文件（所有解压结果均通过 `diff -rq` 字节级校验），对比早期单线程版本与当前多核 + `sevenz-rust2` + `zlib-rs` 版本：

| 测试项 | 优化前 | 优化后 | 提速倍率 |
| :--- | :--- | :--- | :--- |
| **`.7z` 解压（多块）** | 1.023s | **0.094s** | **10.87x** |
| **`.7z` 解压（MT LZMA2）** | 0.784s | **0.103s** | **7.60x** |
| **`.7z` 压缩** | 39.394s | **18.759s** | **2.10x** |
| **`.zip` 解压** | 0.171s | **0.036s** | **4.74x** |
| **`.zip` 压缩** | 2.088s | **0.158s** | **13.2x** |
| **`.tar.gz` 压缩** | 0.228s | **0.061s** | **3.74x** |

## 安装与使用

### Windows 安装（推荐）
1. 前往 **Releases** 页面下载 `ZPack-Setup-0.2.0.exe`。
2. 双击运行即可完成安装，无需管理员权限（默认安装至 `%LocalAppData%\ZPack`）。
3. 在资源管理器中右键任意压缩包或文件夹即可直接使用，也可从开始菜单打开 **ZPack** 主界面。

### 从源码编译

需要 Rust（Edition 2024，Rust 1.85+），**无需安装任何 C/C++ 编译器**。

**Windows（编译主程序 + 单文件安装包）：**
```powershell
git clone https://github.com/zhlmnet/zpack
cd zpack
.\build_installer.ps1
# 生成路径：dist\ZPack-Setup-0.2.0.exe
```

**macOS / Linux（命令行版本）：**
```bash
git clone https://github.com/zhlmnet/zpack
cd zpack
cargo build --release --bin zpack
# 生成路径：target/release/zpack
```

## 命令行用法

```bash
# 压缩文件或目录（根据目标后缀自动选择格式）
zpack a archive.zip file1.txt folder/
zpack a archive.7z folder/
zpack a archive.tar.gz folder/
zpack a archive.zpk folder/
zpack a -m0 store_only.zip folder/   # 仅存储不压缩

# 解压（保留目录结构）
zpack x archive.7z [目标目录]

# 扁平解压（忽略子目录，全部解压到目标目录）
zpack e archive.zip [目标目录]

# 查看归档内文件列表（原始大小、压缩后大小、压缩率、CRC32）
zpack l archive.zip

# 校验归档完整性（不写入磁盘）
zpack t archive.7z

# Windows 资源管理器右键菜单与卸载管理（仅 Windows）
zpack --install-menu
zpack --uninstall-menu
zpack --uninstall
```

## 项目结构

```text
├── Cargo.toml               # 纯 Rust 依赖配置与 LTO Release 优化参数
├── build.rs                 # Windows 图标与 HiDPI Manifest 嵌入脚本
├── build_installer.ps1      # Windows 一键编译主程序与单文件安装包脚本
├── assets/
│   ├── zpack.ico            # 主程序与归档文件图标
│   └── zpack.manifest       # Common Controls v6 + PerMonitorV2 高分屏清单
├── installer/
│   └── zpack.iss            # 可选 Inno Setup 安装包脚本
└── src/
    ├── main.rs              # CLI 与 Windows GUI / 右键菜单统一入口
    ├── archive.rs           # 多格式引擎、自适应内存调度、多核 ZIP/7Z/TAR.GZ
    ├── zpk.rs               # 自研并行分块 .zpk 归档格式
    ├── i18n.rs              # 系统语言自动检测与四语本地化
    ├── gui_win32.rs         # 原生 Win32 Carbon Dark 图形界面
    ├── win_menu.rs          # 右键菜单、文件图标关联与暗黑进度对话框
    └── bin/
        └── setup.rs         # 单文件 Rust 安装器
```

## 致谢与署名

- **AI 署名：** 本程序由 **Gemini（Google）** 编写。
- **核心纯 Rust 生态依赖：** `sevenz-rust2`、`lzma-rust2`、`zip`、`flate2`（`zlib-rs`）、`tar`、`windows-sys`。

## 开源协议

本项目基于 [MIT License](LICENSE) 开源。
