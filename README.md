# TubeFDTD

三维光学 FDTD 求解器，包含 Python 计算内核、Rust 中文桌面工作台和独立的 Slurm 或 Windows 任务后端。可以从 CPU 示例开始，也可以用自己的三维几何或光学模型。

**[工作台 0.3.0 构建指南](Tools/TubeFDTD-UI/workbench-v3/README.md)** · [光学模型交换](Tools/TubeFDTD-UI/workbench-v3/OPTICS.md) · [LSF 导出脚本](Tools/TubeFDTD-UI/workbench-v3/exporter/TubeFDTD.lsf) · [独立后端与命令行](Tools/TubeFDTD-UI/workbench-v3/backend/README.md) · [更新记录](CHANGELOG.md)

| 我想做什么 | 从这里开始 |
|---|---|
| 用 Python 推进一个三维算例 | 运行下方平面波示例，默认使用 CPU |
| 建模和看场图 | [编译工作台](Tools/TubeFDTD-UI/workbench-v3/README.md)，导入 [玻璃块样例](Tools/TubeFDTD-UI/workbench-v3/Examples/Optics/glass.json)，或打开微管与波导示例 |
| 迁移 Lumerical FDTD 工程 | 在有许可的源机[导出一次](Tools/TubeFDTD-UI/workbench-v3/exporter/README.md)，在工作台独立读取 JSON 和计算 |
| 管理远端任务 | 按站点配置 [SSH 客户端](Tools/TubeFDTD-UI/workbench-v3/remote/README.md)，选择 [Slurm 后端](Tools/TubeFDTD-UI/workbench-v3/backend/README.md) 或 [Windows 单槽队列](Tools/TubeFDTD-UI/workbench-v3/backend/windows/README.md)，支持 CLI 和 GUI 交替接入 |
| 管理固定四卡整圆对照 | Windows 工作台可安装[大规模求解控制器](Tools/TubeFDTD-UI/workbench-v3/large/README.md)。需站点预装兼容预设，仅收取摘要，不接收编辑器草稿 |

工作台与 Python 包独立编号。当前公开源码版保留 Python 内核 0.1.1rc1。安装 Python 包只安装内核。工作台提供源码、构建步骤和示例，运行库和集群配置需要在使用端准备。

## Python 求解器

用 Python 在三维直角网格上推进 Maxwell 方程。NumPy 后端适合小算例和离散公式核对，单卡 CUDA 后端适合更大的场域。两者共用 SI 单位、Yee 交错网格和端口读出约定。

## 运行第一个算例

进入源码根目录，使用 Python 3.10 或更新版本。建议在独立虚拟环境中安装。下列命令只需要 CPU。

```sh
python -m pip install .
python examples/plane_wave.py
python -m unittest discover -s tests -v
```

示例在 32 × 6 × 4 的周期真空网格上构造一个沿 +x 传播的波。它用四阶 x 差分的离散色散关系计算相位，推进 96 步，核对 Ey 和 Z₀Hz 的最大绝对误差小于 10⁻¹¹ V/m，并检查有限窗口谱通量为正。输入在内存中生成。CPU 测试默认跳过 CUDA 项。

也可以直接调用求解器。下面的单点初值用于检查数组和步数。

```python
from tube_fdtd import Grid, Solver

grid = Grid([50e-9] * 20, [50e-9] * 10, [50e-9] * 8)
sim = Solver(grid, eps_r=2.25)
sim.e[1, 10, 5, 4] = 1.0
sim.step(12)
print(sim.steps, grid.dt, sim.e.shape)
```

## 安装选项

| 组件 | 依赖与范围 |
| --- | --- |
| 基础包 | NumPy ≥1.24 且 <3。CPU 默认 FP64，也可用 FP32。 |
| 大截面端口 | `python -m pip install ".[ports]"` 安装 SciPy ≥1.10。横向点数超过 512 时求模需要稀疏本征求解器。 |
| 单卡 CUDA | `python -m pip install ".[cuda12]"` 安装 CuPy CUDA 12.x 13.6.0。需要可用的 NVIDIA 驱动、CUDA 12.x 运行库、头文件和 NVRTC。请使用与所选 Python 匹配的依赖版本。 |

单卡运行前检查设备空闲与可用显存。Windows 下需让 CUDA 安装目录和 DLL 可被当前进程找到。可先运行 `python -c "import cupy as cp; cp.show_config()"` 检查。将 `Solver` 的参数设为 `backend="cuda"`，首次使用会通过 NVRTC 编译随包提供的 `yee.cu` 和内嵌核。推进仅支持 FP32，频域累加使用 FP64。保持同一设备和当前流，计时前后调用 `sim.synchronize()`。

在空闲设备上，可按当前 shell 选择一条命令运行含 CUDA 的测试。该测试会比较独立表和共享表在整块及尾段读回的 E/H 复场。

```powershell
$env:TUBEFDTD_TEST_CUDA = "1"
python -m unittest discover -s tests -v
```

```sh
TUBEFDTD_TEST_CUDA=1 python -m unittest discover -s tests -v
```

## 监视器显存

默认每个面板各自保存权重。若同一求解器有多个频序和步数一致的窄带面板，可在首次推进前调用一次 `share_panel_weights`。下面的片段可独立运行，需要单卡 CUDA。

```python
from tube_fdtd import Grid, Solver
from tube_fdtd.panel import PanelSpectrum, share_panel_weights

grid = Grid([40e-9] * 24, [40e-9] * 8, [40e-9] * 8)
sim = Solver(grid, backend="cuda")
sim.e[1, 12, 4, 4] = 1.0
planes = [
    PanelSpectrum(grid, (slice(i, i+1), slice(1, 6), slice(1, 6)),
                  [200e12, 200.25e12], steps=273)
    for i in (8, 16)
]
groups = share_panel_weights(sim, planes)
sim.step(273, monitors=planes)
sim.synchronize()
electric, magnetic = planes[0].result()
print(groups, electric.shape, magnetic.dtype)
```

只共享只读系数，样本缓存、复矩、计数器和输出仍各自独立。移除共享调用即可回到独立表。构造面板时仍会生成各自的主机权重，`device_bytes` 仍按独立表预算。实际显存降幅随面板组合和分配器变化，推进速度没有保证。

`PanelSpectrum` 仅支持单卡多频窄带。若八阶展开余项界超过 10⁻¹⁶，改用直接积分的 `Spectrum` 或 CUDA `StreamSpectrum`。单频监视器不参与共享。按相同的时间点读回，提前刷新部分块会改变浮点累加顺序。

## 数值约定与限制

- `Grid` 接收三轴单元宽度，单位 m。默认二阶差分，x 可选 `x_order=4, x_closure="consistent"`。默认周期边界，`PML(cells=(nx, ny, nz))` 指定每侧吸收层厚度，层数计入网格。零层的方向保持周期。
- 材料为非磁、无色散的实标量或对角相对介电常数，分量至少为 1。时域数组顺序为 (3, nx, ny, nz)。第 n 步存 E(nΔt) 和 Z₀H((n−½)Δt)。
- `Spectrum.result()` 使用正号傅里叶积分，返回频点在前的复场，单位 V·s/m 和 A·s/m。面通量单位 W·s²。端口 `scattering` 按同频入射模振幅归一，功率比为模平方。零复振幅的相位无定义。
- `Observations` 组合两端口、一个体监视器与六面通量盒。`tiled_readout` 可分块导出完整频谱。器件计算需另行验证网格、边界、时间窗和源归一化。示例只检查离散传播。

## 版本与许可

Python 内核 **0.1.1rc1**，桌面工作台 **0.3.0**。内核版本与依赖见 [pyproject.toml](pyproject.toml)，变更见 [CHANGELOG.md](CHANGELOG.md)。本仓库尚未指定项目许可证。第三方依赖按各自许可证使用。
