"""TubeFDTD 0.3.0. Data-only reader for tube-optics/1 and native portable scenes.

The validation and mapping path uses the Python standard library alone, also on
the Slurm login host. Never evaluate a project property as code or a pathname.
"""
import argparse
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import uuid

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from common import Fault, decode, encode, sha, inside, read_limit

C = 299792458.
LIMIT = 8 << 20
AXES = 'xyz'
SOLIDS = {'Rectangle','Circle','Ring'}
GROUPS = {'Layout Group', 'Structure Group'}
REASONS = {
    'Mesh':'局部网格覆盖无法映射到均匀网格',
    'ModeSource':'模式源需要已验证的模场、相位与功率归一化',
    'ModeExpansionMonitor':'模式展开监视器没有等价投影',
    'Port':'端口和模态展开尚未映射',
    'Polygon':'多边形顶点可查阅，尚未验证实体离散',
    'Analysis Group':'分析组可能改变模型或依赖脚本，仅保留静态清单',
}


def require(test, message):
    if not test:
        raise Fault('UNSUPPORTED', message)


def number(x):
    return type(x) in (int,float) and abs(x) <= sys.float_info.max


def positive(x):
    require(number(x) and x > 0, '需要有限正值')
    return x


def count(x, maximum):
    require(positive(x) <= maximum and int(x)==x, f'需要 1 至 {maximum} 的整数')
    return int(x)


def flag(x):
    require(type(x) in (int,float,bool) and x in (0,1), '开关应为 0 或 1')
    return bool(x)


def validate_tree(item, depth=0):
    require(depth <= 36, 'JSON 嵌套过深')
    if type(item) is dict:
        if '_type' in item:
            values = item['_data']
            require(type(values) is list, 'LSF 数组需要 _data 列表')
            if item['_type'] == 'matrix':
                size, complex_ = item['_size'],item['_complex']
                if size==[] and complex_ is False and values==[] and len(item)==4:
                    return
                require(set(item)=={'_size','_type','_data','_complex'} and
                        type(size) is list and 1 <= len(size) <= 6 and
                        all(type(n) is int and 0 < n <= 262144 for n in size)
                        and math.prod(size) <= 262144 and type(complex_) is bool and
                        len(values) == math.prod(size)*(1+int(complex_)) and all(map(number,values)),
                        '矩阵维数、体积、精度或实虚长度异常')
            else:
                require(item['_type']=='cell' and set(item)=={'_type','_data'}, '未知 LSF 单元格式')
        for k,v in item.items():
            require(len(k)<=256, '属性名过长')
            validate_tree(v,depth+1)
    elif type(item) is list:
        require(len(item)<=524288, '数组超限')
        for v in item:
            validate_tree(v,depth+1)
    elif isinstance(item,str):
        require(len(item)<=LIMIT and '\x00' not in item, '无效字符串')
        item.encode('utf8')
    else:
        require(item is None or type(item) is bool or number(item), '数值超出可表示范围')


def vector(x):
    if number(x):
        return [x]
    require(x['_type']=='matrix' and not x['_complex'] and
            sum(n>1 for n in x['_size'])<=1, '需要实数向量')
    return x['_data']


def nm(x):
    require(number(x) and abs(x)<1e4, '无效的米制坐标')
    # Suppress insignificant SI roundoff at exact cell boundaries.
    return float(format(x*1e9,'.15g'))


def xyz(p, suffix=''):
    return [nm(p[k+suffix]) for k in AXES]


def index(x):
    if isinstance(x,str):
        require(re.fullmatch(r'[0-9.+eE-]{1,48}',x.strip()), '折射率是表达式、张量或复数，无法按常数导入')
        x=float(x)
    require(number(x) and 1<=x<=1e8, '仅支持常数实折射率 n≥1')
    return x


def rotation(p, group):
    q=[0.,0.,0.,1.]
    if group and 'rotation 1' not in p:
        return q
    for i,label in enumerate(('first','second','third'),1):
        angle=p['rotation '+str(i)]
        require(number(angle) and abs(angle)<=36000, '旋转角异常')
        if angle:
            axis=p[label+' axis'].lower()
            require(axis in ('x','y','z'),'旋转轴不受支持')
            a=math.radians(angle)*0.5
            r=[0.,0.,0.]
            r[AXES.index(axis)]=math.sin(a)
            x,y,z=r
            w=math.cos(a)
            u,v,s,t=q
            q=[w*u+t*x+y*s-z*v, w*v+t*y+z*u-x*s, w*s+t*z+x*v-y*u, w*t-x*u-y*v-z*s]
    return q


def place(o):
    p=o['props']
    group=o['type'] in GROUPS
    require(not o['parent'] or flag(p['use relative coordinates']), '嵌套对象未使用局部坐标')
    return dict(translation_nm=xyz(p), rotation_xyzw=rotation(p,group), scale=[1,1,1])


def geometry(o):
    p,kind=o['props'],o['type']
    if kind in GROUPS:
        return 'group',{}
    if kind=='Rectangle':
        half=[positive(x)*.5 for x in xyz(p,' span')]
        return 'box', dict(lo_nm=[-x for x in half],hi_nm=half)
    base=dict(axis='Z',center_nm=[0,0,0],length_nm=positive(nm(p['z span'])))
    require(not flag(p.get('make ellipsoid',0)),'椭圆截面无法映射为圆柱')
    if kind=='Circle':
        return 'cylinder',dict(base,diameter_nm=2*positive(nm(p['radius'])))
    outer,inner=positive(nm(p['outer radius'])),positive(nm(p['inner radius']))
    require(outer>inner and math.isclose(abs(p['theta stop']-p['theta start']),360,abs_tol=1e-10),
            '仅支持完整圆环且外径须大于内径')
    return 'hollow_tube',dict(base,outer_diameter_nm=2*outer,wall_nm=outer-inner)


def domain(p, report):
    require(p['dimension']=='3D',f"维度 {p['dimension']} 未映射，须三维域")
    require(p['mesh type']=='uniform',f"网格 {p['mesh type']} 尚未映射")
    require(p['dt stability factor']==.9,'仅支持 Courant 0.9')
    require(not any(flag(p['allow grading in '+k]) for k in AXES), '非均匀网格分级未支持')
    require(not flag(p.get('use bfast fdtd',0)) and not flag(p.get('always use complex fields',0)),
            'BFAST 或复场求解未支持')
    require(p['background material']=='<Object defined dielectric>', '背景材料库依赖未授权或色散未映射')
    n=index(p['index'])
    bc={k+' '+side:p[k+' '+side+' bc'] for k in AXES for side in ('min','max')}
    require(all(v=='PML' for v in bc.values()),'仅支持六面 PML，原边界 '+str(bc))
    layers=vector(p['pml layers'])
    require(len(layers) in (1,6) and len(set(layers))==1, '各面 PML 层数须一致')
    m=count(layers[0],128)
    pitch=[positive(nm(p['d'+k])) for k in AXES]
    span=xyz(p,' span')
    cells=[positive(s)/h for h,s in zip(pitch,span)]
    require(all(abs(round(x)-x)<1e-7 and x>=2 for x in cells),'域跨度须为格距的整数倍')
    shape=[round(x)+2*m for x in cells]
    require(math.prod(shape)<=2000000, '网格超过工作台 200 万格限制')
    origin=[x-s/2-m*h for x,s,h in zip(xyz(p),span,pitch)]
    grid=dict(origin_nm=origin,pitch_nm=pitch,shape=shape,courant=.9,x_order=2,x_closure='legacy')
    boundary=dict(cpml_cells=[m]*3,order=3,target=1e-9,alpha_hz=2e12)
    dt=.9/(C*math.hypot(*(1e9/h for h in pitch)))
    duration=positive(p['simulation time'])
    steps=count(math.ceil(duration/dt),100000)
    require(all(not flag(p['user specified mesh '+k]) for k in AXES) and
            all(p['mesh cells '+k]==shape[i]-2*m for i,k in enumerate(AXES)), '源端实际格数或自定义网格与均匀格距不一致')
    require(flag(p['same settings on all boundaries']), '未支持分面异参 PML')
    require(math.isclose(positive(p['dt']), dt,rel_tol=1e-10),'源端时间步与网格不一致')
    report('mesh',f"网格 {pitch} nm，{p.get('mesh refinement','')} → Yee 电边阶梯化，曲面、界面及小缝会有离散误差。")
    report('pml',f"六面 {p.get('pml type','PML')} {m} 层 → 域外等厚 CPML，三阶，目标幅反射 10⁻⁹，α=2 THz。边界反射可能变化。")
    auto=flag(p['use early shutoff'])
    report('time',f"{duration*1e15:.8g} fs，提前停止 {int(auto)}，阈值 {p.get('auto shutoff min','未给')} → 固定 {steps} 步（{steps*dt*1e15:.8g} fs）。尾场截断会改变谱。")
    return grid,boundary,dt,steps,n


def point(g,coords,offset):
    return [math.floor((x-o)/h-f+.5+1e-10) for x,o,h,f in
            zip(coords,g['origin_nm'],g['pitch_nm'],offset)]


def snapped(g,ijk,offset):
    return [float(format(o+(i+f)*h,'.12g')) for i,f,o,h in zip(ijk,offset,g['origin_nm'],g['pitch_nm'])]


def dipole(p,world,g,dt,steps,report):
    require(p['dipole type']=='Electric dipole' and p['phase']==0, '仅支持零相位电偶极')
    if flag(p['record local field']):
        report('local','原偶极启用局域场记录。本版保留末步原场和监视面频谱，舍弃偶极自场时序与源功率分析，不能据此计算 Purcell 因子。')
    a,b=(math.radians(p[k]) for k in ('theta','phi'))
    direction=[math.sin(a)*math.cos(b),math.sin(a)*math.sin(b),math.cos(a)]
    axis=max(range(3),key=lambda i:abs(direction[i]))
    require(all(i==axis or abs(x)<1e-12 for i,x in enumerate(direction)), '仅支持沿单根笛卡尔轴的偶极')
    wave=p if flag(p['override global source settings']) else world
    require(wave['pulse type']=='standard' and not flag(wave['eliminate dc']), '非标准脉冲或 DC 处理未映射')
    freq=positive(wave['frequency'])
    offset=positive(wave['offset'])
    sigma=positive(wave['pulselength'])/(2*math.sqrt(math.log(2)))
    require(freq*dt<.5 and offset<=steps*dt,'载频超出 Nyquist 限制或源峰值在时窗外')
    moment=p['total amplitude']
    require(number(moment) and moment!=0 and
            math.isclose(moment,p['base amplitude']*p['amplitude'],rel_tol=1e-12), '偶极矩与基准幅度不符')
    fields=[.5 if i==axis else 0 for i in range(3)]
    coords=xyz(p)
    ijk=point(g,coords,fields)
    require(all(0<=i<n for i,n in zip(ijk,g['shape'])), '源超出网格')
    comp='E'+AXES[axis]
    report('position',f"源中心 {coords} nm → {comp} 电边 {snapped(g,ijk,fields)} nm。近场采样位置随网格偏移。")
    report('pulse',f"标准电偶极 {moment:.9g} C·m，载频 {freq/1e12:.9g} THz，延时 {offset*1e15:.8g} fs，脉宽 {wave['pulselength']*1e15:.8g} fs。采用高斯正弦偶极矩负差分，未复刻短脉冲优化 {wave.get('optimize for short pulse')} 和端点平滑 {wave.get('eliminate discontinuities')}，频谱尾部会变化。")
    return dict(kind='electric_dipole',component=comp,ijk=ijk,moment_cm=moment*(1 if direction[axis]>0 else -1),
                center_step=offset/dt,sigma_steps=sigma/dt,frequency_hz=freq)


def monitor(p,world,g,dt,name,report):
    kind=p['monitor type']
    require(kind in ('2D X-normal','2D Y-normal','2D Z-normal'),f'监视类型 {kind} 未支持')
    axis='XYZ'.index(kind[3])
    require(all(flag(p['output '+f]) for f in ('Ex','Ey','Ez','Hx','Hy','Hz','power')) and
            not any(flag(p['output P'+k]) for k in AXES) and not flag(p['record data in pml'])
            and p['simulation type']=='All', '仅支持内区全 E/H 与积分功率，无额外逐点 P 输出')
    require(str(p['apodization']).lower()=='none' and flag(p['standard fourier transform']) and
            not flag(p['partial spectral average']) and not flag(p['total spectral average']),
            '加窗、非标准 DFT 或谱平均未映射')
    settings=p if flag(p['override global monitor settings']) else world
    sampling=settings['sample spacing']
    if sampling=='uniform':
        lo,hi=positive(settings['minimum frequency']),positive(settings['maximum frequency'])
        size=count(settings['frequency points'],4096)
        require(hi>=lo and (hi==lo or size>1),'单频须有明确频率')
        wl=flag(settings['use wavelength spacing'])
        if wl:
            lo,hi=C/hi,C/lo
        freqs=[lo+(hi-lo)*i/max(1,size-1) for i in range(size)]
        if wl:
            freqs=[C/x for x in reversed(freqs)]
    else:
        require(sampling=='custom',f'频率采样 {sampling} 未支持')
        freqs=vector(settings['custom frequency samples'])
    require(1<=len(freqs)<=4096 and all(0<x<.5/dt for x in freqs),'频点数或频率超限')
    center=xyz(p)
    ijk=point(g,center,[.5]*3)
    region=[]
    for i,k in enumerate(AXES):
        require(p['down sample '+k.upper()]==1,'空间降采样未支持')
        if i==axis:
            low,high=ijk[i],ijk[i]+1
        else:
            radius=positive(nm(p[k+' span']))/2
            low,high=[math.floor((center[i]+sign*radius-g['origin_nm'][i])/g['pitch_nm'][i]+.5+1e-10)
                      for sign in (-1,1)]
        require(0<=low<high<g['shape'][i], '频域面越界或跨度不足')
        region.append([low,high,1])
    coord=snapped(g,ijk,[.5]*3)[axis]
    report('plane',f"{kind}，{center[axis]} → {coord} nm。原插值 {p['spatial interpolation']} → 格心 E/H，区域 {region}，改变局部场和面通量。")
    report('dft',f"原时间抽样间隔 {p['down sample time']} 步 → 每步累积 {len(freqs)} 点复频谱与正法向通量。采用矩形窗，无源归一化，不能直接解释为透射率。")
    return dict(id=name,kind='spectrum',axis=axis,region=region,frequencies_hz=freqs)


# v261 can export identical objects for different effective materials. Mesh order
# and ordinal are provenance, never evidence that a heterogeneous overlap is safe.
MATERIAL_NOTE = '。异材重叠区缺少有效材料信息，不能按顺序推断。'
LEGACY_NOTE = '，同序按源树后者覆盖。'


def _dot(u, v):
    return sum(a*b for a,b in zip(u,v))


def _cross(a, b):
    return (a[1]*b[2]-a[2]*b[1], a[2]*b[0]-a[0]*b[2], a[0]*b[1]-a[1]*b[0])


def _vec(v, n=3):
    require(type(v) is list and len(v)==n and all(map(number,v)), '材料检查需要有限的几何向量')
    return tuple(float(x) for x in v)


def _world(node, nodes, cache, path=()):
    key=node['id']
    if key in cache:
        return cache[key]
    require(key not in path and len(path)<64 and type(node['enabled']) is bool,'父组循环、层数或开关无效')
    t=node['transform']
    shift=_vec(t['translation_nm'])
    scale=_vec(t['scale'])
    q=_vec(t['rotation_xyzw'],4)
    length=math.hypot(*q)
    require(min(scale)>0 and 0<length<math.inf, '无效的缩放或旋转')
    x,y,z,w=(v/length for v in q)
    a=tuple(tuple(u*s for u,s in zip(row,scale)) for row in (
        (1-2*(y*y+z*z),2*(x*y-z*w),2*(x*z+y*w)),
        (2*(x*y+z*w),1-2*(x*x+z*z),2*(y*z-x*w)),
        (2*(x*z-y*w),2*(y*z+x*w),1-2*(x*x+y*y))))
    enabled=node['enabled']
    if node['parent'] is not None:
        parent=nodes[node['parent']]
        require(parent['kind']=='group', '父级必须是组')
        pa,offset,active=_world(parent,nodes,cache,path+(key,))
        shift=tuple(s+_dot(r,shift) for r,s in zip(pa,offset))
        a=tuple(tuple(_dot(r,c) for c in zip(*a)) for r in pa)
        enabled=enabled and active
    cache[key]=(a,shift,enabled)
    return cache[key]


def _envelope(node, a, shift):
    # An affine box encloses every supported primitive, including rotated rings.
    # Keep the hole when two cylinders share their radial frame and centre.
    geo=node['geometry']
    shell=None
    if node['kind']=='box':
        low,high=_vec(geo['lo_nm']),_vec(geo['hi_nm'])
        center=tuple((x+y)/2 for x,y in zip(low,high))
        half=tuple((y-x)/2 for x,y in zip(low,high))
    else:
        center=_vec(geo['center_nm'])
        axis=('X','Y','Z').index(geo['axis'])
        tube=node['kind']=='hollow_tube'
        radius=positive(geo['outer_diameter_nm' if tube else 'diameter_nm'])/2
        half=tuple(positive(geo['length_nm'])/2 if i==axis else radius for i in range(3))
        inner=radius-positive(geo['wall_nm']) if tube else 0
        shell=(axis,a,inner,radius)
    c=tuple(b+_dot(r,center) for r,b in zip(a,shift))
    edges=tuple(tuple(h*x for x in col) for h,col in zip(half,zip(*a)))
    span=tuple(sum(map(abs,r)) for r in zip(*edges))
    require(min(half)>0 and all(math.isfinite(x) for x in c+span) and
            all(x-h<x+h for x,h in zip(c,span)), '材料检查遇到无效或低于数值精度的几何尺寸')
    return c,edges,span,shell


def _separate(a,b):
    ca,ea,sa,ha=a
    cb,eb,sb,hb=b
    # Only separate positive-volume interiors. Touching faces are allowed;
    # the raster independently rejects double claims on actual Yee samples.
    if any(x+r<=y-s or y+s<=x-r for x,r,y,s in zip(ca,sa,cb,sb)):
        return True
    if ha and hb and ca==cb and ha[:2]==hb[:2] and (ha[2]>=hb[3] or hb[2]>=ha[3]):
        return True
    # Separating axes of two parallelepipeds, valid with nonuniform parent scale.
    delta=tuple(y-x for x,y in zip(ca,cb))
    for i,j in ((ea,ea),(eb,eb),(ea,eb)):
        for k,u in enumerate(i):
            for v in (j[k+1:] if i is j else j):
                normal=_cross(u,v)
                distance=abs(_dot(delta,normal))
                if distance>0 and distance>sum(abs(_dot(e,normal)) for e in ea+eb)*(1+1e-12):
                    return True
    return False


def material_conflicts(nodes, materials):
    # Pure Python for both the reader and the Slurm login-side validator.
    # Mesh/CSG are native additions. Their final masks are checked in Raster.sample.
    by_id={n['id']:n for n in nodes}
    eps={m['id']:m['eps_r'] for m in materials}
    require(len(nodes)==len(by_id)<=512 and len(materials)==len(eps)<=1024,'材料或实体编号重复或超限')
    cache,items,problems={},{},{}
    for node in nodes:
        if node['kind'] not in ('box','cylinder','hollow_tube'):
            continue
        a,t,active=_world(node,by_id,cache)
        if not active:
            continue
        key=node['id']
        er=eps[node['material']]
        require(number(er) and er>=1,'介电常数无效')
        shape=_envelope(node,a,t)
        for other,(previous,other_er) in items.items():
            if er==other_er or (key in problems and other in problems) or _separate(shape,previous):
                continue
            # Bound output to one concrete counterpart per affected object.
            for i,j in ((other,key),(key,other)):
                if i in problems:
                    continue
                names=[k+' '+str(by_id[k].get('name',''))[:72] for k in (i,j)]
                problems[i]=dict(id=i+'.overlap', level='block',object=names[0],
                    message=f'{names[0]} 与 {names[1]} 存在异材重叠或无法排除相交。导出件缺少重叠区的有效材料，不能依赖网格顺序或树顺序。请在源端消除重叠后重新导出，或撤销导致相交的编辑。')
        items[key]=(shape,er)
    return list(problems.values())


class MaterialConflict(Fault):
    def __init__(self, packet):
        row=next(r for r in packet['report'] if r['id'].endswith('.overlap'))
        super().__init__('MATERIAL_CONFLICT',row['message'],row['object'],'消除异材重叠后重新检查。')
        self.packet=packet


def parse_exchange(raw):
    require(len(raw)<=LIMIT,'源文件超过 8 MiB')
    doc=decode(raw)
    validate_tree(doc)
    require(set(doc)==set('schema units source exporter global_source global_monitor objects'.split()) and
            doc['schema']=='tube-optics/1' and doc['exporter']=='TubeFDTD/0.3.0' and doc['units']=='m,s,Hz,deg',
            '未知工程版本、单位或资源。v1 仅支持内嵌 JSON 数据，不接受外链和 HDF5。')
    source=doc['source']
    require(set(source)=={'product','version','file'} and source['product']=='Lumerical FDTD' and
            re.fullmatch(r'[^/\\:\x00-\x1f]{1,250}\.fsp',source['file'],re.I)
            and re.fullmatch(r'[0-9A-Za-z. _-]{1,100}',source['version']), '来源记录无效，须仅含源文件名与版本')
    require(doc['objects']['_type']=='cell','对象清单须为 LSF cell')
    objs=doc['objects']['_data']
    require(0<len(objs)<=512,'仅接收 1 至 512 个对象')
    report=[]
    def issue(code,message,level='block',o=None):
        label=o['id'] if o else 'model'
        report.append(dict(id=label+'.'+code,object=label+' '+o['name'] if o else '工程',
                           message=message,level=level))
    if source['version']!='8.35.4413':
        issue('version',f"未核实的源端版本 {source['version']}，本版只验证 v261 / 8.35.4413")
    known=decode((HERE/'optics_fields.json').read_bytes())
    for name in ('global_source','global_monitor'):
        if set(doc[name])!=set(known[name]):
            issue(name,'全局源或监视器字段不完整，或有未映射的额外设置')
    tree={}
    seen,active,ordinals={},set(),{}
    # Instance IDs are unique even when two components share identical parameters.
    for i,o in enumerate(objs,1):
        require(set(o)==set('id name type parent ordinal enabled props diagnostics'.split()) and
                all(isinstance(o[k],str) and len(o[k])<=2048 for k in ('name','type','diagnostics','parent'))
                and o['id']==f'o{i}' and isinstance(o['props'],dict), '对象 ID、类型或字段异常')
        key,parent,t=o['id'],o['parent'],o['type']
        require(not parent or parent in seen, f'{key} 父对象缺失或循环')
        ordinals[parent]=ordinals.get(parent,0)+1
        require(count(o['ordinal'],512)==ordinals[parent], f'{key} 对象树次序不连续')
        tree[key]=tree.get(parent,())+(ordinals[parent],)
        seen[key]=o
        if not flag(o['enabled']) or (parent and parent not in active):
            issue('off','源对象或父级禁用，保留原始值供查阅，不参加计算。','info',o)
            continue
        active.add(key)
        if t in known:
            extra=o['props'].keys()-set(known[t])
            missing=set(known[t])-o['props'].keys()
            if missing:
                issue('missing','缺少源端属性 '+str(sorted(missing)[:5]),o=o)
            if extra:
                issue('fields','存在未映射属性 '+str(sorted(extra)[:5]),o=o)
        if o['diagnostics']:
            if t=='Structure Group' and o['diagnostics']=='Static children only. No setup, analysis, or parameter scripts.':
                issue('static','只还原现有静态实例，原参数化及组脚本不可用。','approx',o)
            else:
                issue('dependency','源端依赖或读取问题 '+o['diagnostics'],o=o)
        if parent and seen[parent]['type'] not in GROUPS:
            issue('container','父对象未映射为布局组或结构组。',o=o)
        if t not in SOLIDS|GROUPS|{'FDTD','DipoleSource','DFTMonitor'}:
            issue('type',REASONS.get(t,'未支持对象 '+t)+'。禁止忽略后求解。',o=o)
        if t in ('FDTD','DipoleSource','DFTMonitor') and parent:
            issue('nested','嵌套源、计算域或监视器的变换尚未验证。',o=o)
    domains=[seen[k] for k in seen if k in active and seen[k]['type']=='FDTD']
    sources=[seen[k] for k in seen if k in active and seen[k]['type']=='DipoleSource']
    monitors=[seen[k] for k in seen if k in active and seen[k]['type']=='DFTMonitor']
    solids=[seen[k] for k in seen if k in active and seen[k]['type'] in SOLIDS|GROUPS]
    for count_ok,code,message in [(len(domains)==1,'domain','需要一个活动 FDTD 域'),
                (len(sources)==1,'source','需要一个活动电偶极'),
                (1<=len(monitors)<=64,'monitors','需要 1 至 64 个频域面'),
                (any(o['type'] in SOLIDS for o in solids),'empty','缺少可计算实体')]:
        if not count_ok: issue(code,message)
    def attempt(obj,func,*args):
        def approx(code,msg):
            issue(code,msg,'approx',obj)
        try:
            return func(obj['props'],*args,approx)
        except (KeyError,ValueError,TypeError,ArithmeticError,Fault) as exc:
            issue('map',str(exc) if isinstance(exc,Fault) else f'参数不完整或不适用 {str(exc)[:96]}',o=obj)
    region=None
    for o in domains:
        conflicts=[f'{k}={v}' for k,v in o['props'].items() if k.endswith(' bc') and v!='PML']
        if conflicts:
            issue('boundary','边界未支持 '+', '.join(conflicts),o=o)
        region=attempt(o,domain)
    nodes=[]
    materials=[]
    solids.sort(key=lambda o:tree[o['id']])
    for order,o in enumerate(solids):
        p,t,name=o['props'],o['type'],o['id']
        try:
            kind,geo=geometry(o)
            mat=None
            priority=0
            if kind!='group':
                mat='m'+name
                require(p['material']=='<Object defined dielectric>' and p['grid attribute name']=='',
                        '材料库、网格属性或色散依赖未映射 '+str(p['material'])[:100])
                n=index(p['index'])
                materials.append(dict(id=mat,name=o['name'],eps_r=n*n))
                rank=count(p['mesh order'],10000)
                flag(p['override mesh order from material database'])
                # Retain the display order only. Heterogeneous overlap blocks below.
                priority=(10001-rank)*513+order
                issue('material',f'常数 n={n:g}，网格顺序 {rank}'+MATERIAL_NOTE,'info',o)
            nodes.append(dict(id=name,name=o['name'],parent=o['parent'] or None,kind=kind,
                     geometry=geo,transform=place(o),priority=priority,enabled=True,visible=True,material=mat))
        except (KeyError,ValueError,TypeError,ArithmeticError,Fault) as exc:
            issue('map',str(exc) if isinstance(exc,Fault) else '缺失几何或材料参数 '+str(exc)[:90],o=o)
    if region:
        grid,boundary,dt,steps,n=region
        materials.insert(0,dict(id='background',eps_r=n*n))
        for o in sources:
            src=attempt(o,dipole,doc['global_source'],grid,dt,steps)
            if src and any(not m<=i<k-m for i,m,k in zip(src['ijk'],boundary['cpml_cells'],grid['shape'])):
                issue('pml','电偶极落入吸收层',o=o)
        planes=[]
        for o in monitors:
            label=o['name']
            if (not re.fullmatch(r'[A-Za-z][A-Za-z0-9_-]{0,62}',label)
                    or re.fullmatch(r'con|nul|prn|aux|com[1-9]|lpt[1-9]',label,re.I)
                    or any(v['id'].lower()==label.lower() for v in planes)):
                label='plane_'+o['id']
                while any(v['id'].lower()==label.lower() for v in planes):
                    label+='a'
            mon=attempt(o,monitor,doc['global_monitor'],grid,dt,label)
            if mon:
                if any(a<m or b>k-m for (a,b,_),m,k in zip(mon['region'],boundary['cpml_cells'],grid['shape'])):
                    issue('pml','监视面与吸收层相交',o=o)
                planes.append(mon)
        if sum(math.prod(b-a for a,b,_ in m['region'])*len(m['frequencies_hz'])*96 for m in planes)>128<<20:
            issue('volume','频域输出超过 128 MiB')
    if not any(r['id'].endswith('.map') for r in report):
        report.extend(material_conflicts(nodes,materials))
    scene=None
    if not any(r['level']=='block' for r in report):
        physics=dict(schema='tube-physics/2.0',grid=grid,boundary=boundary,steps=steps,
                     source=src,monitors=planes,optimized=False)
        scene=dict(schema='tube-scene/2.0',id='optical',revision=1,display_unit='nm',
                   note='FDTD 导入 · '+source['file'],background='background',materials=materials,
                   nodes=nodes,physics=physics,optics=dict(raw=raw.decode('utf8'),sha256=sha(raw),
                                                           report=report,accepted=[]))
        require(len(encode(scene))<=LIMIT,'另存场景超过 8 MiB')
    return dict(scene=scene, report=report, objects=objs)


def verify_scene(scene, ready=True):
    o=scene['optics']
    require(scene['schema']=='tube-scene/2.0' and set(o)=={'raw','sha256','report','accepted'} and
            o['sha256']==sha(o['raw'].encode()),'光学工程版本或源摘要不符')
    packet=parse_exchange(o['raw'].encode())
    if any(r['id'].endswith('.overlap') for r in packet['report']):
        raise MaterialConflict(packet)
    require(packet['scene'] is not None, '原始工程包含阻断项')
    if o['report']!=packet['report']:
        # Accept exactly the old informational wording, after revalidating raw.
        # Keep the saved document byte-for-byte for the desktop's equality check.
        legacy=[dict(r,message=r['message'].removesuffix(MATERIAL_NOTE)+LEGACY_NOTE)
                if r['id'].endswith('.material') and r['message'].endswith(MATERIAL_NOTE)
                else r for r in packet['report']]
        require(o['report']==legacy,'兼容报告遭修改')
        packet['report']=legacy
    # A valid source may now overlap after editing dimensions, parent transforms,
    # material assignments or enabled state. Never trust stored diagnostics here.
    conflicts=material_conflicts(scene['nodes'],scene['materials'])
    if conflicts:
        raise MaterialConflict(dict(packet,scene=None,report=packet['report']+conflicts))
    accepted=o['accepted']
    needs={r['id'] for r in packet['report'] if r['level']=='approx'}
    require(type(accepted) is list and len(accepted)==len(set(accepted)) and set(accepted)<=needs,
            '确认项有重复或未知 ID')
    if ready:
        require(set(accepted)==needs,'求解前请逐项确认 '+', '.join(sorted(needs-set(accepted))))
    require(scene['physics']['source']['kind']=='electric_dipole','不能用其他源替换导入电偶极')
    require(len(scene['nodes'])<=512,'过多实体')
    require(type(scene['physics']['steps']) is int and 0<scene['physics']['steps']<=100000,
            '求解步数超限')
    require(0<math.prod(scene['physics']['grid']['shape'])<=2000000,'网格超出 200 万格')
    packet['scene']=scene
    return packet


def verify_bundle(item):
    raw=item['optical_scene'].encode()
    require(sha(raw)==item['scene_sha256'],'冻结工程摘要不符')
    scene=decode(raw)
    verify_scene(scene)
    require(encode(scene['physics'])==encode(item['physics']),'输入物理参数与工程不一致')
    require({n['id']:n['geometry']['sha256'] for n in scene['nodes'] if n['kind']=='mesh'}
            ==item['assets_sha256'], 'CAD 资源摘要不符')


def inspect_file(path):
    require(not path.is_symlink() and path.is_file(),'请选择普通 JSON 或 .tubeproj 文件')
    raw=read_limit(path,LIMIT)
    doc=decode(raw)
    if doc.get('schema')=='tube-scene/2.0':
        validate_tree(doc)
        packet=verify_scene(doc,False)
        for n in doc['nodes']:
            if n['kind']=='mesh':
                geo=n['geometry']
                data=read_limit(inside(geo['path'],path.parent),64<<20)
                require(sha(data)==geo['sha256'],'CAD 摘要不符')
        return packet
    return parse_exchange(raw)


def edit(scene,sizes,accepted):
    o=scene['optics']
    for key in accepted:
        if key not in o['accepted']:
            o['accepted'].append(key)
    for setting in sizes:
        key,axis,val=setting.split(':')
        i=AXES.index(axis.lower())
        require(len(axis)==1,'轴需为 x、y 或 z')
        node=next((n for n in scene['nodes'] if n['id']==key),None)
        require(node and node['kind']=='box','请指定长方体 ID')
        geo=node['geometry']
        center=(geo['lo_nm'][i]+geo['hi_nm'][i])/2
        radius=positive(float(val))/2
        geo['lo_nm'][i]=center-radius
        geo['hi_nm'][i]=center+radius
    if sizes or accepted:
        scene['revision']+=1
    verify_scene(scene,False)


def solve(out,precision,engine,sha256):
    target=dict(engine=engine,precision=precision,profile=None,device_index=0 if engine=='local.gpu' else None)
    body=dict(bundle='bundle',target=target,input_sha256=sha256)
    for op in ('preflight','launch'):
        req=dict(v=2,id='optics',op=op,body=body)
        process=subprocess.run([sys.executable,'-I','-B','-X','utf8',str(HERE/'worker.py'),'--stdio'],
                               input=encode(req),capture_output=True,cwd=out,timeout=390)
        with (out/(op+'.jsonl')).open('xb') as f:
            f.write(process.stdout)
        events=[decode(line) for line in process.stdout.splitlines()]
        require(events and process.returncode==0, str(events[-1]['body'] if events else process.stderr[-300:]))
        last=events[-1]['body']
        if op=='preflight':
            body.update(ticket=last['ticket'],run_id=str(uuid.uuid4()))
        else:
            require(last['state']=='exported' and sha((out/'result.json').read_bytes())==last['manifest_sha256'],
                    '求解结果未完整导出')
    result=decode((out/'result.json').read_bytes())
    require(result['input_sha256']==sha256 and result['steps_done']>0,'结果与准备输入不符')
    for row in result['arrays']:
        data=read_limit(inside(row['file'],out),128<<20)
        require(sha(data)==row['sha256'] and len(data)==row['bytes'],'结果数组损坏')
    return dict(manifest='result.json',steps=result['steps_done'],flux_w_s2=result['flux_w_s2'],
                precision=precision,engine=engine)


def small_model(scene):
    g=scene['physics']['grid']
    require(len(g['shape'])==3 and all(type(n) is int and n>=2 for n in g['shape']) and
            0<len(scene['nodes'])<=8 and all(n['kind'] in ('group','box','cylinder','hollow_tube')
            for n in scene['nodes']) and math.prod(g['shape'])*len(scene['nodes'])<=200000,
            '登录端仅支持微型内嵌模型准备，较大工程请使用桌面准备后提交')


def prepare(scene,out,compact=False):
    # Project-controlled filenames cannot affect imports, the executable or the output root.
    verify_scene(scene)
    require(all(n['kind']!='mesh' for n in scene['nodes']), '混合 CAD 工程需用桌面工作台准备')
    if compact:
        small_model(scene)
    import worker
    from convert import prepare as convert
    versions=worker.identity()
    out.mkdir(mode=0o700)
    original=Path.cwd()
    try:
        os.chdir(out)
        with open('model.tubeproj','xb') as f:
            f.write(encode(scene))
        _,result=convert(dict(project='model.tubeproj'),versions,login=compact)
        return result
    finally:
        os.chdir(original)


def main():
    parser=argparse.ArgumentParser(description='TubeFDTD 0.3.0 · 光学工程检查、另存和计算')
    parser.add_argument('action',choices=['inspect','check','save','prepare','solve'])
    parser.add_argument('file',type=Path)
    parser.add_argument('--out',type=Path)
    parser.add_argument('--accept',action='append',default=[],help='逐条指定已阅读的近似 ID')
    parser.add_argument('--box',action='append',default=[],help='以中心为基准修改尺寸，例 o2:x:500，单位 nm')
    parser.add_argument('--precision',choices=['fp64','fp32'],default='fp64')
    parser.add_argument('--engine',choices=['local.cpu','local.gpu'],default='local.cpu')
    args=parser.parse_args()
    packet=inspect_file(args.file)
    scene=packet['scene']
    if args.action=='inspect':
        sys.stdout.buffer.write(encode(packet))
        return 0
    if not scene:
        sys.stdout.buffer.write(encode(dict(status='blocked',report=packet['report'])))
        return 3
    edit(scene,args.box,args.accept)
    pending=[r['id'] for r in packet['report'] if r['level']=='approx' and r['id'] not in scene['optics']['accepted']]
    display_report=[dict(r,message=r['message'].removesuffix(LEGACY_NOTE)+MATERIAL_NOTE)
                    if r['id'].endswith('.material') and r['message'].endswith(LEGACY_NOTE)
                    else r for r in packet['report']]
    summary=dict(status='pending' if pending else 'mapped',pending=pending,
                 source_sha256=scene['optics']['sha256'],objects=len(packet['objects']),report=display_report)
    if args.action!='check':
        require(args.out and not os.path.lexists(args.out),'须指定新输出文件或目录 --out')
        out=args.out.absolute()
        if args.action=='save':
            require(not any(n['kind']=='mesh' for n in scene['nodes']),'含外部 CAD 请用桌面另存整个目录')
            with out.open('xb') as f:
                f.write(encode(scene))
            require(inspect_file(out)['scene']==scene,'回读不一致')
        else:
            headless=(HERE/'src').is_dir() and not (HERE/'cad.py').is_file()
            require(not headless or args.action=='prepare','计算端求解必须通过 Slurm 调度')
            summary.update(prepare(scene,out,compact=headless))
            if args.action=='solve':
                summary.update(solve(out,args.precision,args.engine,summary['input_sha256']))
                summary['status']='exported'
                if args.precision=='fp32':
                    summary['warning']='电偶极 FP32 抵消点可能超差，仅供诊断。请用 CPU FP64 复核。'
    sys.stdout.buffer.write(encode(summary))
    return 0


if __name__=='__main__':
    try:
        sys.exit(main())
    except MaterialConflict as exc:
        info=exc.packet if sys.argv[1]=='inspect' else dict(status='blocked',report=exc.packet['report'])
        sys.stdout.buffer.write(encode(info))
        sys.exit(0 if sys.argv[1]=='inspect' else 3)
    except Exception as exc:
        print('导入或执行失败 · '+str(exc)[:700],file=sys.stderr)
        sys.exit(2)
