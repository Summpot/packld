# packld

`packld` 是一个用 Rust 编写的链接器驱动。它在最终链接之前压缩 ELF 和 COFF 目标文件、静态库及 Rust `.rlib` 中符合条件的数据段。Linux 还支持压缩 DWARF 调试段。适合带有字典、模板、离线目录和查找表的程序。

最终产物使用系统的 ELF 或 PE 加载器。机器码、入口点、动态重定位、TLS 模板和异常展开表保留原生格式。**只包含代码或已压缩资源的精简程序可能完全不缩小**。压缩数据会产生一次启动解压和额外的私有内存开销。请用实际工作负载测量 [体积、构建耗时与启动延迟](benchmarks/README.md)。

## 安装

预编译包中只需将对应宿主系统和 CPU 的 `packld` 或 `packld.exe` 放入 `PATH`。目标程序仍需对应平台的编译器驱动、系统库和链接器。一个宿主程序包含四种目标平台的数据初始化代码，可以配合交叉工具链使用。

源码构建需要 Rust 1.89 或更高版本、Cargo、宿主 C 编译器及能生成 x86-64 和 AArch64 的 ELF、COFF 目标文件的 Clang。Linux 可安装 GCC、Clang、LLVM、LLD 和 binutils。Windows 需要 Visual Studio C++ Build Tools、Windows SDK 及 LLVM。可用 `PACKLD_CLANG` 指定 Clang 的完整路径。保持 `ZSTD_SYS_USE_PKG_CONFIG` 未设置，构建使用锁定版本的 Zstandard 源码。

```sh
cargo install --path . --locked
packld --packld-version
packld --packld-help
```

### Cargo

在项目或工作区根目录的 `.cargo/config.toml` 中配置对应目标。下列各节可独立使用。

```toml
[target.x86_64-unknown-linux-gnu]
linker = "packld"

[target.aarch64-unknown-linux-gnu]
linker = "packld"

[target.x86_64-pc-windows-msvc]
linker = "packld"

[target.aarch64-pc-windows-msvc]
linker = "packld"

[target.x86_64-pc-windows-gnu]
linker = "packld"

[target.x86_64-pc-windows-gnullvm]
linker = "packld"

[target.aarch64-pc-windows-gnullvm]
linker = "packld"
```

照常执行 `cargo build`、`cargo run` 或 `cargo test --workspace`。构建脚本、过程宏、测试程序、可执行文件和动态库各自使用 Cargo 选择的链接目标。无需额外的 Cargo 子命令或对成品执行处理脚本。

| 链接调用 | 默认后端 | 交叉编译注意事项 |
| --- | --- | --- |
| Linux 编译器驱动 | `cc`，LLVM 位码使用 `clang -fuse-ld=lld` | 例如设置 `PACKLD_REAL_LINKER=aarch64-linux-gnu-gcc` |
| ELF 原始链接器 | `ld`，LLVM 位码使用 `ld.lld` | 传递正确的仿真模式和库路径 |
| Windows MSVC | Visual Studio 的 `link.exe`，LLVM 位码或未发现 MSVC 时使用 `lld-link` | 安装目标的 CRT 和 SDK，显式选择后端时可设置目标 `LIB` |
| Windows GNU | 优先选择 `<arch>-w64-mingw32-gcc`，再找 `gcc` 或 Clang | ARM64 使用 LLVM-MinGW 和 Rust 的 `aarch64-pc-windows-gnullvm` |

原生的 Rust Thin LTO 和 Fat LTO 可直接在 Cargo profile 中配置。使用跨语言 LTO 时，用 `clang -flto=thin` 编译 C/C++，给 rustc 传入 `-Clinker-plugin-lto`，使用能读取两侧 LLVM 位码的 LLD。位码保持原样，压缩范围是传给最终链接器的原生目标段。LLVM 插件在链接器内部新生成的段不会被再次加工。参见 [Rust 跨语言 LTO 文档](https://doc.rust-lang.org/rustc/linker-plugin-lto.html)。

### C 和 C++

Linux Clang 可直接使用绝对路径。此时 `packld` 接收原始链接器参数。

```sh
PACKLD_FLAVOR=ld PACKLD_REAL_LINKER=/usr/bin/ld \
  clang++ -O2 -fuse-ld="$(command -v packld)" main.cpp assets.a -o app
```

需要 `-fuse-ld=packld` 形式时，在 Clang 的链接器搜索路径中放置名为 `ld.packld` 的符号链接。对于只接受预设链接器名称的 GCC，可使用独立工具目录和 `-B` 指定 `ld`。设置绝对后端路径可以避免再次调用包装器。

```sh
mkdir -p tools/packld
ln -s "$(command -v packld)" tools/packld/ld
PACKLD_REAL_LINKER=/usr/bin/ld g++ -B"$PWD/tools/packld/" main.o assets.a -o app
```

Windows 的 MSVC 开发者终端可直接执行下列命令。使用 MinGW 时，把对应 GCC 或 LLVM-MinGW 的 `bin` 放入 `PATH`，并为直接传入的 C++ 链接命令指定 `PACKLD_REAL_LINKER=g++.exe`。

```powershell
clang++ -std=c++17 -O2 -fuse-ld=packld main.cpp assets.lib -o app.exe
cl /nologo /O2 /c main.c
packld /NOLOGO /OUT:app.exe main.obj assets.lib
```

## 资源选择

默认的 `auto` 模式检查较大的 `.rodata`、`.rdata`、`.data` 及其子段，也识别专用段 `.packld` 和 `.packld.*`。[普通 Rust 静态数组](tests/fixtures/plain.rs) 无需修改源码即可使用。只需要处理明确指定的资源时设置 `PACKLD_DATA=marked`。将字节数组与指针表分开能提高命中率。

```rust
#[unsafe(link_section = ".packld")]
static INDEX: [u8; include_bytes!("index.bin").len()] = *include_bytes!("index.bin");

pub fn index() -> &'static [u8] {
    &INDEX
}
```

```c
#if defined(_MSC_VER)
#pragma section(".packld", read)
#define PACKLD_ASSET __declspec(allocate(".packld"))
#else
#define PACKLD_ASSET __attribute__((section(".packld")))
#endif

PACKLD_ASSET const unsigned char lookup[262144] = { 1, 2, 3, 4 };
```

标记段仍需满足大小、净节省量和重定位条件。默认以 1 MiB 为块并行压缩。每个块选择压缩后的字节或原文，顺序固定。每段计入记录头和对齐后，Zstd 至少要节省 48 KiB，misa77 至少要节省 4 KiB。最终体积还受链接器对齐、代码回收和解码器大小影响。

## 环境变量

| 变量 | 默认值 | 取值和作用 |
| --- | --- | --- |
| `PACKLD_REAL_LINKER` | 自动 | 单个可执行文件名或路径，不包含命令行参数 |
| `PACKLD_FLAVOR` | `auto` | `cc` 代表编译器驱动，`ld` 代表 GNU 风格原始链接器，`msvc` 代表 LINK 风格 |
| `PACKLD_ALGORITHM` | `zstd` | `zstd` 或 `misa77`，仅控制运行时数据编码 |
| `PACKLD_LEVEL` | Zstd 为 `3`，misa77 为 `1` | Zstd 接受 `-7..22`，misa77 Light 接受 `1..5` |
| `PACKLD_JOBS` | 可用 CPU 数，上限 8 | `1..256`，每次链接的工作线程数。Cargo 并发链接时可降低该值 |
| `PACKLD_MIN_BYTES` | `131072` | 候选数据段的最小字节数，至少 4096 |
| `PACKLD_DATA` | `auto` | `auto`、`marked` 或 `off` |
| `PACKLD_DEBUG` | `auto` | ELF DWARF 可用 `zlib`、`zstd` 或 `off`。自动模式对可压缩的调试段使用 zlib |
| `PACKLD_DETERMINISTIC` | `1` | 控制 PE 时间戳、增量链接和 PDB 路径的可复现选项 |
| `PACKLD_TRACE` | `0` | `1` 在标准错误输出后端、算法、线程、输入统计和链接前耗时 |
| `PACKLD_DISABLE` | `0` | `1` 禁用转换和可复现选项，交给原生后端 |
| `PACKLD_CLANG` | `clang` | 仅在从源码构建 packld 时使用 |

示例使用 4 个工作线程和 misa77 Light 第 2 档。

```sh
PACKLD_ALGORITHM=misa77 PACKLD_LEVEL=2 PACKLD_JOBS=4 PACKLD_TRACE=1 cargo build --release
```

```powershell
$env:PACKLD_ALGORITHM = "misa77"
$env:PACKLD_LEVEL = "2"
$env:PACKLD_JOBS = "4"
$env:PACKLD_TRACE = "1"
cargo build --release
```

仅修改链接器读取的环境变量可能命中 Cargo 既有构建缓存。对比时请使用独立的构建目录或让目标重新链接。跟踪字段 `assets`、`dwarf` 和 `members` 分别统计被改写的数据段、调试段和归档成员。静态库仍按符号需求提取，因此 `raw` 和 `packed` 反映链接前输入，不能直接作为成品压缩率。

排查某个程序的启动或链接差异时，设置 `PACKLD_DISABLE=1` 并重新链接，保留相同的原生后端。若只需停用启动解压，设置 `PACKLD_DATA=off` 即可继续使用 ELF 调试信息压缩和可复现链接选项。要完全移除驱动，删除对应目标的 `linker = "packld"` 配置。

## 运行时和边界

- Rust 驱动按参数顺序收集目标文件，使用私有临时目录保存改写副本。GNU 32/64 位索引、COFF 双索引、成员顺序和长文件名表随偏移更新。常规 GNU thin archive 的外部成员按原库目录解析。嵌套偏移、缺失成员、BSD 归档和不支持的格式交给原生后端。
- ELF 数据使用原生相对重定位定位零填充区。可执行文件通过 `.preinit_array` 和带幂等保护的 `.init_array` 进行初始化，共享库只使用后者。PE 通过 CRT 的 `.CRT$XIAA` 在常规 C++ 构造函数前初始化。解码器是随程序静态链接的 C 代码，Zstd 使用固定工作区。目标程序无需安装压缩库。
- 写入只发生在非可执行数据页。只读数据按页单独对齐，恢复后通过 `mprotect(PROT_READ)` 或 `VirtualProtect(PAGE_READONLY)` 封存。可写数据继续可写。运行时检查块长度、解码结果和内存保护，失败时终止进程。启动后文件内的压缩副本和恢复出的匿名数据页可能同时驻留。
- ELF 跳过含重定位的数据段、合并段、TLS、组段、含 IFUNC 或预初始化表的同一目标文件，以及共享库对外可见的数据。PE 跳过可合并的 COMDAT 和一般的带重定位段。MinGW 只额外处理尾部不超过 64 KiB、含同一目标文件内绝对地址的只读 `.rdata`，这些地址由原生链接器填写。
- 自定义入口、链接脚本、无 CRT 或部分链接等已识别的特殊调用会关闭运行时数据转换。跨目标文件的 IFUNC 解析器、早期 TLS 回调、特殊加载器或自定义初始化顺序可能在数据恢复前访问对象。此类项目应只标记常规初始化后才访问的资源，或设置 `PACKLD_DATA=off`。
- ELF 调试信息按 [ELF gABI](https://gabi.xinuos.com/elf/03-sheader.html) 写入 `SHF_COMPRESSED`。原生链接器负责对调试重定位求值和输出压缩段。显式的 `--compress-debug-sections` 和剥离选项优先。Zstd 调试段需要后端和调试器都支持。PE 的 CodeView 与 PDB 沿用原生工具链。
- 固定输入字节、路径、工具链和链接参数时，压缩块及其顺序与工作线程数无关。Windows 默认请求可复现 PE 并关闭增量链接。常规 `/DEBUG` 使用独立 PDB 后发布，防止已有 PDB 的年龄字段改变 PE。显式的时间戳、增量链接、`FASTLINK`、构建脚本生成值及工具链自身的非确定性仍由调用方控制。MSVC 的独立 PDB 文件不保证逐字节一致。
- GNU 和 MSVC 响应文件支持 UTF-8、带 BOM 的 UTF-16LE 和嵌套引用，总输入限制 64 MiB，最大嵌套 24 层。后端诊断和退出码传回调用方。仅允许一个链接进程写同一个输出路径。

## 验证

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --release --locked
python benchmarks/bench.py --builds 11 --starts 61 --output target/benchmark.json
```

端到端测试依赖 Clang、LLVM 的归档工具、LLD 和宿主 C++ 工具链。Linux 还使用 GNU `ar` 和 `readelf`。基准另外需要 Python 3.10+ 和 UPX，可用 `--upx` 指定路径。

- [工作区测试](tests/cargo.rs) 构建含构建脚本、过程宏、静态 Rust 库、可执行文件和 `cdylib` 的工作区。验证 Cargo 命令、Thin/Fat LTO、六线程 TLS、panic 展开、析构、只读页和动态加载。
- [工具链测试](tests/toolchains.rs) 调用 C/C++、Rust 和原生链接器，覆盖默认选择、关闭转换、归档索引、惰性提取、跨语言 LTO、可写数据、W^X、响应文件、错误码和不同并行度的二进制哈希。
- [CI 配置](.github/workflows/test.yml) 包含 Linux 和 Windows 的 x86_64、AArch64 作业。Windows 的 MSVC 宿主还可将同架构的 MinGW 工具链放入 `PATH` 后设置 `PACKLD_TEST_TARGET`，运行 `cargo test --locked --test cargo`。目标架构须能在宿主进程中加载 DLL。

### 0.1.0 验证范围

| 平台 | 验证环境 | 覆盖内容 |
| --- | --- | --- |
| Linux x86_64、AArch64 | QEMU 全系统，Debian GNU 工具链、GCC 14、Clang 19 | 从源码构建、工作区、C++、动态库、DWARF、LLVM LTO 和可复现链接 |
| Windows x86_64 | Windows 11，MSVC、LLD、MinGW GCC 16、LLVM-MinGW | 工作区、DLL、C++、位码链接、PDB、响应文件和性能基准 |
| Windows ARM64 | QEMU AArch64 与 Wine 10，MSVC ABI 和 LLVM-MinGW | ARM64 版 packld 调用 LLD，运行工作区产物、C++、DLL、两类 LTO 和线程测试。未在原生 Windows ARM64 主机上验证 |

### 本地打包

`tools/package.py` 使用 Python 3.11+，从 Cargo 的目标目录创建 ZIP 或 tar.gz，并在 `target/dist` 中写入 `SHA256SUMS`。压缩包内含可执行文件、源码、测试、基准和许可声明。按需指定一个或多个 `--target`，省略时要求四个发布目标都已构建。

```sh
cargo build --locked --release --target x86_64-unknown-linux-musl
python tools/package.py --target x86_64-unknown-linux-musl
```

分发包含 Zstandard 初始化代码的程序时请保留相应的 [第三方许可声明](THIRD_PARTY_NOTICES.txt)。
