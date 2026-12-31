# TubeFDTD Workbench 0.3.0

中文三维光学工作台。Rust 负责建模、交互与任务管理，Python 在独立进程中运行三维 Yee 网格求解器。可以直接从随附样例开始，无需 Lumerical 许可。仓库提供源码、示例与构建说明，第三方运行库由使用者在本机安装。

[光学模型与兼容范围](OPTICS.md) · [Lumerical 导出](exporter/README.md) · [工作台 SSH 设置](remote/README.md) · [Slurm 部署](backend/README.md) · [Windows 单槽队列](backend/windows/README.md) · [四卡预设](large/README.md) · [开发导览](DEVELOPMENT.md)

## 先试一个模型

在仓库根目录打开终端。推荐 Python 3.11、NumPy 1.26.4 和当前稳定版 Rust。下面的静态检查不提交计算，也不接触集群。

```sh
cd Tools/TubeFDTD-UI/workbench-v3
python prepare.py
python -I -B -X utf8 local/optics.py check Examples/Optics/glass.json
```

玻璃块示例应识别四个对象。返回的 `pending` 表示需要阅读并确认八项近似。可以先查看工程草稿。请保留真实模型的来源和单位，审阅转换报告中的每个对象。

## 构建桌面程序

在上述工作台目录执行。用 `prepare.py` 按摘要对照本仓库中的七个内核文件，并在 `Tools/TubeFDTD-rc1` 建立仅供运行时使用的本地副本。修改过的副本不会被覆盖。请保留 LF 换行。使用 `--stage` 还会生成或校验独立后端需要的 `bin/remote-package`。

### Windows x64

使用 PowerShell、Python 3.11 x64 和 Rust 工具链。若使用 MSVC 目标，须准备对应的链接器和 Windows SDK。公开源码也使用 Windows GNU 工具链做过编译检查。

```powershell
py -3.11 -m venv venv
.\venv\Scripts\python.exe -m pip install numpy==1.26.4
.\venv\Scripts\python.exe prepare.py --stage
cargo build --locked --release --bin TubeFDTD
Copy-Item -LiteralPath .\target\release\TubeFDTD.exe -Destination .\bin\TubeFDTD.exe
.\bin\TubeFDTD.exe
```

### macOS

在配有 Rust 与命令行开发工具的 Mac 上，以本机架构构建。已在 Apple Silicon 上验证桌面启动、本机 CPU FP64、SSH 配对和远端结果读取。下面的方式生成本机临时签名的应用，依赖用户目录中的 Python 环境，不可直接复制到其他机器。

```sh
runtime="$HOME/Library/Application Support/TubeFDTD/venv"
python3.11 -m venv "$runtime"
"$runtime/bin/python3" -m pip install numpy==1.26.4
python3.11 package_macos.py
open "$HOME/Applications/TubeFDTD.app"
```

打包脚本会校验内核和远端包，按锁文件构建。已有同名应用时可用 `--output` 指定新的 .app 路径。转换由 `local/mac_worker.py` 在子进程中执行。父进程每隔约 50 毫秒检查常驻内存，超过 2 GiB 或 120 秒时终止转换。采样间隔内的短时内存峰值可能超过该值。

也可从源码目录直接启动。

```sh
python3.11 -m venv venv
venv/bin/python3 -m pip install numpy==1.26.4
venv/bin/python3 prepare.py --stage
cargo build --locked --release --bin TubeFDTD
cp target/release/TubeFDTD bin/TubeFDTD
./bin/TubeFDTD
```

如设置了 `CARGO_TARGET_DIR`，请从该目录的 `release` 子目录复制。程序按 `bin` 的上一级定位资源，保留整个工作台及准备好的内核目录。默认项目和历史保存在用户应用数据目录。设置绝对路径 `TUBE_STUDIO_ROOT` 可将新任务放在独立目录。

## 使用与边界

1. 在首页打开示例或新建工程。选择模型树中的对象，编辑位置、尺寸和材料。导入 OBJ 或 STL 时请指定原单位。检查网格剖面中的间隙、薄壁与实际介电常数分布。
2. 已有 Lumerical 工程时，在有许可的源机上运行 [TubeFDTD.lsf](exporter/TubeFDTD.lsf)，把导出的 JSON 复制到工作台。支持范围见[兼容说明](OPTICS.md)。v1 只接受内嵌数据，不读取原始 `.fsp`、外链数据或商业材料数据库。无法确定材料归属时阻止求解。
3. 预检后选择本机 CPU FP64 开始。短时窗示例仅用于软件回归。在 Windows 上复测 400 和 500 nm 玻璃块时，CPU 和单卡 GPU 的四组 FP32 结果均通过五频通量检查，但均未通过末步场的逐点判据。FP32 仅供诊断，详见[玻璃块精度对照](OPTICS.md#如何判断兼容)。请用 CPU FP64 复核，并单独检验网格、时间窗和边界收敛。有限窗谱通量不直接代表器件耦合效率。
4. 打开结果页选择场分量和切面，使用光标读数并导出 CSV 或 PNG。远程任务从 Ctrl+4 进入独立后端管理，必须先配置站点。远程任务受理后可关闭工作台，再从同一后端接回。

### 普通工程与固定预设

- 普通工程可以使用本机引擎，也可在 Ctrl+4 连接 Slurm 或 [Windows 单槽队列](backend/windows/README.md)。普通远端每个任务限 1–100000 步、1–64 个监视面，结果数组合计须小于 31 MiB，含结果清单至多 32 MiB。新远端任务的监视面和 CAD 网格节点不能使用精确小写的 ID `fixture_only`，它是演示数据标记。请在源模型改名并重新准备。本机求解和旧结果的读取规则不变。配置或配对丢失时，请先从原后端查询任务，避免重复投递。
- 本机和普通远端的 `result.json` 单独限 1 MiB。每个监视面的名称、区域、数组说明、频率和通量都会占用清单空间。即使数组很小也可能超限。看到预警时，建议保持激励、网格和采样窗口不变，将各面的频率按原顺序分批，保留各批输入及结果。实际通量的字节数要到导出时才能确定。
- Windows 的大规模求解页只管理[站点预装的固定整圆预设](large/README.md)。可选安装命令为 `python prepare.py --large`，可与 `--stage` 合用。它有独立的状态、提交确认和取消确认。选择此页不会传送普通输入或取消原任务。
- 普通结果默认输出 `slice.csv`、`slice.png`、`flux.csv` 和 `metadata.json`。通量列为 `monitor_index,frequency_hz,flux_W_s2`。勾选详细导出后改为 `field.csv`、`field.png`、`config.json`、`flux.csv` 和 `metadata.json`，通量列为 `run_id,monitor_id,axis,frequency_hz,flux_w_s2`。两者单位均为 W·s²，每次使用新目录。带标注的 RGB 画布超过 128 MiB 时请改用默认切片。配置可能包含原始模型，请核实分享范围。

### 可选组件

- **CUDA** 需要匹配的 NVIDIA 驱动和 CuPy 环境。Windows 的依赖版本见 [requirements-win64.txt](requirements-win64.txt)。安装到工作台使用的虚拟环境中。GPU 仅支持 FP32 推进。
- **STEP / STP** 需要单独安装 CAD 组件。Windows x64、CPython 3.11 可用下方 PowerShell 命令将[指定版本](local/cad_requirements.txt)安装到当前用户的 `%LOCALAPPDATA%\TubeFDTD\cad-v2`。桌面端和独立几何测试默认共用此目录。其他平台须核对相应 wheel 和哈希。OBJ 和 STL 导入不需要该组件。

```powershell
$cad = Join-Path $env:LOCALAPPDATA 'TubeFDTD\cad-v2'
.\venv\Scripts\python.exe -m pip install --only-binary=:all: --no-deps --require-hashes --target "$cad" -r .\local\cad_requirements.txt
```

- **Slurm** 采用系统 SSH、独立后端和用户级配对。示例中的分区与地址是占位值。部署前请根据站点调整 [调度策略](backend/README.md)，核实资源和计费条件。不要将 SSH 凭据、用户配置、配对数据或私有工程提交到版本库。
- **Windows 服务端** 的实例初始化与 SSH 端点使用 [AsyncSSH](backend/windows/requirements.txt)。仅在提供该服务的机器安装。桌面控制器使用系统 OpenSSH。

## 回归检查

以下命令在工作台根目录运行，`python` 应指向装有 NumPy 的虚拟环境。输出目录使用未被其他运行占用的新名称。

最后一条 `geometry.py` 会读取 STEP 和 STP 文件，已在 Windows 验证。若工作台目录已有 `.\TubeFDTD\cad-v2`，Windows 桌面端会优先让导入和准备子进程使用它。独立脚本读取 `LOCALAPPDATA` 指向的绝对目录下的 `TubeFDTD/cad-v2`。若提示缺少 OCCT，请按[可选组件](#可选组件)核对两个依赖及版本，换用新的输出目录名重试。

macOS 桌面端为子进程设置的路径不会传到独立终端。独立测试前请确认有兼容本机架构和 Python 版本的两个 CAD 包并核对哈希。若已将它们安装在 `$HOME/Library/Application Support/TubeFDTD/cad-v2`，可在最后一条命令前加 `LOCALAPPDATA="$HOME/Library/Application Support"`，仅对该命令生效。这里的 Windows wheel 清单不能直接用于 macOS。尚未在 Mac 实机验证此测试。

```sh
cargo test --locked --workspace --release
python -I -B prepare.py --stage
python -B -m unittest discover -s backend -v
python -I -B large/test_large.py -v
python -I -B -X utf8 local/tests/exchange.py Examples/Optics/glass.json
python -I -B -X utf8 local/tests/overlap.py
python -I -B -X utf8 local/tests/gaps.py runs/gaps-01
python -I -B -X utf8 local/tests/geometry.py runs geometry-01
```

Windows 还可执行 `python -I -B -X utf8 backend/windows/test_winqueue.py` 验证单槽队列。以上后端与预设测试使用合成输入、临时目录和模拟调度，无需真实站点。涉及跨卡计算、导入真实工程或实机发布的检查见[开发导览](DEVELOPMENT.md)。
