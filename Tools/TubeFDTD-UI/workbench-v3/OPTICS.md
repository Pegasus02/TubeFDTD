# TubeFDTD 0.3.0　从 FDTD 导出到独立求解

已授权的源机负责一次导出。工作台读取模型参数，使用自研内核生成新的场和频谱。验证过的源端为 Windows Lumerical FDTD v261，内部版本 8.35.4413。导出后可将 JSON 单独移机，无需原机、商业 API、许可证服务或 .fsp。当前版本不直接打开 .fsp。

[源机脚本](exporter/TubeFDTD.lsf) · [源机操作](exporter/README.md) · [工作台操作](README.md) · [远端命令行](backend/README.md)

## 先用随包玻璃块走一遍

1. 在源机打开可信副本，核对布局与已生成的子对象。在脚本编辑器运行一次 TubeFDTD.lsf，选新位置，文件名用 project.json 等英文名。中文目录已验证，v261 直接用中文文件名可能不落盘。检查返回路径和文件，再复制。使用现成示例时直接从下一步开始。

2. 在工作台首页选「导入 FDTD 光学工程」，或拖入 [glass.json](Examples/Optics/glass.json)。在「源对象」核对 FDTD、glass、drive、out。兼容报告应有八项近似及一条材料说明。只有逐项接受后才能准备求解。若要稍后决定，先打开草稿。勾选只代表同意采用所列计算方法。

3. 先用原尺寸检查网格。长方体折射率为 1.5，X 方向 400 nm，Y 与 Z 各 1000 nm。内部域 2400 × 1600 × 1600 nm，50 nm 等距，外附六面各 8 层 CPML，总格数 64 × 48 × 48。选择本机 CPU FP64，预检通过后启动。结果页切到频谱，选择 out 和第 3 个频点。默认导出原尺寸 `slice.png`、`slice.csv` 和按监视器序号列出的 `flux.csv`。勾选「详细导出（含配置）」可另存带标注的 `field.png`、`field.csv`、按任务与监视器标识列出的 `flux.csv` 和独立的 `config.json`。保留整个输出目录。配置可能包含原模型，分享前请核对授权和内容。

4. 在模型树选 glass，把「尺寸」第一个数值改为 500，按回车，另存为新的 .tubeproj，再移到另一个目录重开。形心应保持不变。重新检查网格、预检、求解。相对介电常数 2.25 的电边从 9600 条变为 12000 条，中心频率 195.243 THz 处的 +X 原始面通量约从 4.96998 × 10⁻⁴⁵ 增至 5.89031 × 10⁻⁴⁵ W·s²。这只验证本例固定 40 fs 时窗下的厚度响应，延至 80 fs 时个别频点变化达 23.18%。先检查时窗、网格与边界收敛，再作器件判断。

5. 远端需要已授权的系统 SSH 账户、核验过的主机指纹、同版后端和空闲配额。按 Ctrl+4 配对，检查队列和资源后选择引擎。点击提交会传输数值输入，其中含导出 JSON 原文、编辑参数和近似确认。仅可提交有权发送的脱敏模型。普通后端受理后，关闭或断开前端不会终止任务。任一配对端可刷新、接入、收取或明确取消。修改参数后另开任务。详见[远端指南](remote/README.md)。大规模页只接受站点预装的固定预设，不能提交导入的光学工程。

## 如何判断兼容

| 情况 | 本版行为 |
|---|---|
| [glass.json](Examples/Optics/glass.json) | 源端真实导出，三维常数玻璃、+Y 标准电偶极、轴向场和功率监视面。以 CPU FP64 为参考。400 和 500 nm 两例在本次 Windows 复测中，CPU FP32 各有 65 和 54 点超限，单卡 FP32 各有 55 和 56 点超限，集中在末步 Z₀H。五频通量通过，四组 FP32 均未通过逐点判据，仅供诊断。此前 Windows 500 nm GPU FP32 最差切面相对 L₂ 为 1.41449 × 10⁻³。 |
| [weak.json](Examples/Optics/weak.json) | 另一个真实导出件，幅度为原例的 0.001 倍，80 fs。用于 P100 FP32 诊断。五频通量对 FP64 最大相对误差 1.09 × 10⁻⁷ 以内。末步场接近零，纯相对误差较大，未验收 FP32 全场精度。 |
| [hierarchy.json](Examples/Optics/hierarchy.json) | 旋转的分组、禁用实体、端口及依赖材料库的实例。只能核对对象与阻断项，不能直接提交。库材料只留名称，不携带库数据。 |
| 可映射实体 | 启用的矩形块、圆柱、完整圆环及静态布局组、结构组。常数、各向同性、无损、非磁性，n ≥ 1。仅单个零相位、单轴标准电偶极，三维等距网格，Courant 0.9，六面同参等层 PML。支持轴向二维频域面，标准矩形窗，完整 E/H 和积分功率。 |
| 逐项近似 | 原网格细化转电边阶梯采样。六面 PML 转 CPML，时间向上取整，提前停止改定长。源和监视面落到网格。标准偶极使用高斯正弦矩的负差分，省略厂商短脉冲修正和源自场时序。频域积分改每步格心采样。 |
| 阻断 | 不能解释的属性、二维、非均匀及局部网格、部分圆环、多边形、材料穿入吸收层、色散、各向异性、损耗或非线性、模式源、端口、模式展开、未映射波形、边界、脚本或外部资源。具体原因见对象诊断和网格检查。禁用项只作清单留存。 |
| 资源边界 | 源或便携工程最多 8 MiB，最多 512 个对象、200 万格、10 万步、64 个源端频域面。每面最多 4096 个频点。数值清单最多 1 MiB，预检还会按设备、场和监视量限制内存及输出大小。直接由远端 CLI 转换另有小模型限额。 |

### 先处理异材重叠

v261 导出件会记录网格顺序和覆盖开关。实测两份工程除文件名外逐字段相同，重开源工程后重叠区折射率却分别为 2 和 1.5。仅凭这些字段无法判定有效材料。当前读取器会列出冲突双方的 ID 和名称，例如 o2 glass 与 o5 inset。旧 JSON、此前已确认的 .tubeproj 以及编辑后新形成的重叠都会受检查。勾选近似、改变树顺序、仅隐藏物体或只改优先级都不能消除阻断。

请在源工程的可信副本中核实目标材料，按需要把相交实体划分为互不重叠的受支持实体，检查材料、边界和接触面后重新导出。如果冲突来自本次编辑，请撤销或移开对象，再检查网格。建议保留上次通过校验的工程，编辑后先检查网格再另存。不同材料的几何体若无法通过包围体排除相交也会保守阻断，曲面或斜放实体可能出现这种情况。完整同轴环按共同变换及内外半径检查。只看不参与计算的禁用对象及真正同介电常数的重叠不会触发这一材料错误。最终还会检查格心和三套电边上的重复占用。

## 命令行与结果回读

在工作台资源根运行，python 指向已安装 NumPy 的本机解释器。第一行不求解，列出对象数、源文件摘要、逐项影响和未确认 ID。inspect 返回完整对象和初始场景，阻断时 scene 为空。check 对阻断返回 3，对文件或执行错误返回 2。只在逐项阅读并接受 glass.json 的全部近似后，才运行另存和求解命令。

先创建 Git 已忽略的 `runs/` 父目录，工程和结果都写入其中。结果内的 `bundle/input.json` 包含完整模型，仅排除工程文件仍可能泄露原文。也可选用仓库外的专用目录。重复运行时请更换工程名和结果目录名，保留已有输出。

```text
python -I -B -X utf8 local/optics.py check "Examples/Optics/glass.json"
python -I -B -c "from pathlib import Path; Path('runs').mkdir(exist_ok=True)"
python -I -B -X utf8 local/optics.py save "Examples/Optics/glass.json" --box o2:x:500 --out "runs/玻璃 500.tubeproj" --accept o1.mesh --accept o1.pml --accept o1.time --accept o3.local --accept o3.position --accept o3.pulse --accept o4.plane --accept o4.dft
python -I -B -X utf8 local/optics.py solve "runs/玻璃 500.tubeproj" --out "runs/结果 500" --engine local.cpu --precision fp64
```

导入时，对象名若包含不支持的字符、首字符不是 ASCII 字母、超过 63 个字符、属于保留名或与已用名称仅大小写不同，会改用 `plane_` 加对象编号生成唯一 ID。请核对导入后的监视面 ID。

最终监视面 ID 须以 ASCII 字母开头，只含 ASCII 字母、数字、下划线和连字符，长度 1–64，忽略大小写后不可重复。计算前会拒绝 AUX、CON、PRN、NUL、COM1–9 和 LPT1–9。本机保留 COM0 和 LPT0 的普通文件兼容，仍须通过运行环境预检。远端 v1 禁止这两个名称，提交前请在源模型中改名并重新导入。历史结果按原名核验输入、数组位置、长度和摘要，请勿改名。

场图默认按物理比例显示。极细长的切面可以勾选“放大短轴预览”以便悬停取样。放大时两轴显示比例不同，请按坐标刻度读数。纹理受设备上限约束时，界面会标注预览尺寸。探针和导出仍使用原始网格。

prepare 只准备数值包。solve 先准备与预检，再核对任务退出、结果清单和每个数组的摘要。结果目录内保留 model.tubeproj、bundle/input.json、bundle/eps.bin、preview.json、切片、预检与推进日志、result.json 和数值数组。桌面求解另有历史和导出操作。源端历史场与自研结果完全分开。旧的原生 CAD、参数化建模和历史结果读取继续可用。

## tube-optics/1 数据约定

| 项 | 语义 |
|---|---|
| 入口与来源 | UTF-8 JSON。schema=tube-optics/1，exporter=TubeFDTD/0.3.0，units=m,s,Hz,deg，source 提供 product、version 与文件基名，global_source 和 global_monitor 保存全局设置。source.file 只是标签。脚本不读取商业历史结果。 |
| 对象和定义 | objects 是 LSF cell。每个实例含唯一 id、name、type、parent、ordinal、enabled、props 和 diagnostics。ID 只在该快照中有效。parent 为空表示根级，ordinal 是同父组内源树顺序。定义使用按值内嵌的几何和材料参数。实例独有位置、旋转、使能及顺序。同名、同参数都不意味着共享定义。动态组件只展开已生成的静态子实例，不保留可执行或联动定义。 |
| 单位和变换 | 源坐标为右手 XYZ，米转纳米乘 10⁹，角度转弧度乘 π/180。局部列向量先缩放，依 first、second、third axis 顺序绕轴旋转，再平移。世界矩阵 = 父矩阵 × T × R₃ × R₂ × R₁ × S。四元数 xyzw，局部圆柱轴 +Z。嵌套实体要求相对坐标。mesh order、覆盖开关和树次序用于追溯，禁止按此推断异材重叠区。 |
| LSF 数组 | 数值按 binary64 解释，折射率也可能是十进制字符串。matrix 的 _size 是逻辑维度，_data 按首轴最快展平，_complex 为真时实部、虚部交错。cell 的 _data 是按序元素。空矩阵只接受空维度、空数据、实数。每矩阵最多 6 维、262144 个逻辑元素，拒绝非有限值和长度不符。仅接受内嵌数据。对照探针中 HDF5 2×3×4 数组在 h5py 下为 4×3×2，须反转轴。v1 不打开 HDF5 或外链。 |
| 激励与采样 | 真空 f=c/λ，c=299792458 m/s，按监视器覆盖开关选全局或对象设置。以源端 total amplitude 校对 base amplitude × amplitude。令 u=t−offset，σ=pulselength/(2√ln2)，p(t)=−p₀ sin(2πfu) exp(−u²/(2σ²))。电边每步叠加 [p(t−Δt)−p(t)]/(ε₀εᵣΔV)。p₀ 为有符号 C·m，ε₀=8.8541878128 × 10⁻¹² F/m。 |
| 频域结果 | E 在 nΔt，H 在 (n−½)Δt。格心面按右开区间，正向法线，逐步求 ΣΔt·exp(+i2πft)。通量取 ½ Re ∫(Ẽ×H̃*)·dA，单位 W·s²，未做入射归一化。不能直接作为实验透射率或耦合效率。 |
| 工程与资源 | .tubeproj 是单个 tube-scene/2.0 JSON。optics.raw 留存原文，sha256 是原文 UTF-8 字节摘要，report 由读取器重建，accepted 记录逐项同意。编辑只改当前节点、材料和物理参数。另加外部 CAD 时改用 project.json 与资源目录，路径必须为其下使用正斜线的相对路径，校验 SHA-256，拒绝越界和链接。整包移机，不执行资源代码。 |
| 数值和校验 | tube-input/2.0 的 optical_scene 为冻结工程原文，scene_sha256 绑定该原文，eps.bin 是 CXYZ 顺序小端 FP32，最后一维最快，C=Ex/Ey/Ez。tube-result/2.0 的末步 E 和 Z₀H 为 CXYZ、小端 FP32 或 FP64，复谱 E、H 为 FCXYZ、小端 complex128。每项均列形状、字节数、单位和 SHA-256。摘要用于核对完整性，不能替代来源核实。 |

[厂商电偶极脉冲与幅度说明](https://optics.synopsys.com/hc/en-us/articles/360034382794-Dipole-source-Simulation-object) · [域跨度与 PML 位置](https://optics.synopsys.com/hc/en-us/articles/360034382414-Always-extend-structures-through-PML-boundary-conditions)
