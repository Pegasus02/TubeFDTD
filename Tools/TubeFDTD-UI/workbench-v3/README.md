# TubeFDTD Workbench 0.3.0

中文三维光学工作台。Rust 负责建模、交互与任务管理，Python 在独立进程中运行三维 Yee 网格求解器。可以直接从随附样例开始，无需 Lumerical 许可。仓库提供源码、示例与构建说明，第三方运行库由使用者在本机安装。

[光学模型与兼容范围](OPTICS.md) · [Lumerical 导出](exporter/README.md) · [工作台 SSH 设置](remote/README.md) · [Slurm 部署](backend/README.md)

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
3. 预检后选择本机 CPU FP64 开始。短时窗示例仅用于软件回归。500 nm 玻璃块的 GPU FP32 测试曾出现末步磁场分量超限，建议用 CPU FP64 复核，并单独检验网格、时间窗和边界收敛。有限窗谱通量不直接代表器件耦合效率。
4. 打开结果页选择场分量和切面，使用光标读数并导出 CSV 或 PNG。远程任务从 Ctrl+4 进入独立后端管理，必须先配置站点。远程任务受理后可关闭工作台，再从同一后端接回。

### 可选组件

- **CUDA** 需要匹配的 NVIDIA 驱动和 CuPy 环境。Windows 的依赖版本见 [requirements-win64.txt](requirements-win64.txt)。安装到工作台使用的虚拟环境中。GPU 仅支持 FP32 推进。
- **STEP / STP** 需要单独安装 CAD 组件。Windows x64、CPython 3.11 可用下方命令安装到工作台的独立组件目录。其他平台须核对相应 wheel 和哈希。OBJ 和 STL 导入不需要该组件。

```powershell
.\venv\Scripts\python.exe -m pip install --only-binary=:all: --no-deps --require-hashes --target .\TubeFDTD\cad-v2 -r .\local\cad_requirements.txt
```

- **Slurm** 采用系统 SSH、独立后端和用户级配对。示例中的分区与地址是占位值。部署前请根据站点调整 [调度策略](backend/README.md)，核实资源和计费条件。不要将 SSH 凭据、用户配置、配对数据或私有工程提交到版本库。

## 回归检查

以下命令在工作台根目录运行，`python` 应指向装有 NumPy 的虚拟环境。几何比较中的 STEP 对照还需要 CAD 组件。输出目录使用未被其他运行占用的新名称。

```sh
cargo test --locked --workspace --release
python -I -B -X utf8 local/tests/exchange.py Examples/Optics/glass.json
python -I -B -X utf8 local/tests/overlap.py
python -I -B -X utf8 local/tests/gaps.py runs/gaps-01
python -I -B -X utf8 local/tests/geometry.py runs geometry-01
```
