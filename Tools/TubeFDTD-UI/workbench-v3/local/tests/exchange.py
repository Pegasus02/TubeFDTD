"""Data-boundary regression for tube-optics/1. Input is an exported, unmodified glass.json."""
import json
from pathlib import Path
from copy import deepcopy
import sys
import tempfile

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from optics import parse_exchange, verify_scene, inspect_file, require, edit, validate_tree
from common import encode,decode,Fault,sha
from raster import Raster

src=Path(sys.argv[1])
model=decode(src.read_bytes())
p=parse_exchange(src.read_bytes())
assert p['scene'] and len(p['objects'])==4
choices=[r['id'] for r in p['report'] if r['level']=='approx']
assert len(choices)==8
results={}
def refused(tag, action):
    try:
        got=action()
        if not isinstance(got,dict) or got.get('scene','') is not None:
            raise AssertionError('accepted '+tag)
        results[tag]=[r['id'] for r in got['report'] if r['level']=='block']
        assert results[tag]
    except Fault as exc:
        results[tag]=str(exc)
def change(tag, action):
    x=deepcopy(model)
    action(x,[a['props'] for a in x['objects']['_data']])
    refused(tag,lambda:parse_exchange(encode(x)))

change('schema',lambda v,p:v.update(schema='tube-optics/2'))
change('units',lambda v,p:v.update(units='nm'))
change('type',lambda v,p:v['objects']['_data'][1].update(type='plugin'))
change('unknown',lambda v,p:p[0].update(executable='hidden'))
change('source_path',lambda v,p:v['source'].update(file='../a.fsp'))
change('asset',lambda v,p:v.update(assets=[{'file':'../a.h5'}]))
change('network',lambda v,p:v.update(assets=[{'file':'https://example.invalid/r'}]))
change('script',lambda v,p:p[1].update(index='__import__("sys").exit(1)'))
change('dispersion',lambda v,p:p[1].update(material='unknown library'))
change('missing index',lambda v,p:p[1].pop('index'))
change('complex n',lambda v,p:p[1].update(index='1.5+0.01i'))
change('mesh',lambda v,p:p[0].update(dx=1e-14))
change('missing boundary',lambda v,p:p[0].pop('z min bc'))
change('symmetry',lambda v,p:p[0].update({'z min bc':'Anti-Symmetric'}))
change('missing pulse',lambda v,p:p[2].pop('offset'))
change('mode',lambda v,p:v['objects']['_data'][2].update(type='ModeSource'))
change('off',lambda v,p:v['objects']['_data'][2].update(enabled=0))
change('magnetic',lambda v,p:p[2].update({'dipole type':'Magnetic dipole'}))
change('off axis',lambda v,p:p[2].update(theta=15))
change('wrong amplitude',lambda v,p:p[2].update(amplitude=.5))
change('missing output',lambda v,p:p[3].update({'output Ey':0}))
change('frequency budget',lambda v,p:v['global_monitor'].update({'frequency points':100000000}))
change('bad parent',lambda v,p:v['objects']['_data'][1].update(parent='o2'))
change('duplicate ID',lambda v,p:v['objects']['_data'][2].update(id='o1'))
refused('duplicate keys',lambda:decode(b'{"x":1,"x":2}'))
for token in ('NaN','Infinity','1e999'):
    refused(token,lambda:decode(token.encode()))
for size,values,cplx in [([1,2],[1],False),([1000,2000],[],False),([2,3],[1]*6,True),([-1],[0],False)]:
    refused('matrix '+str(size),lambda:validate_tree(dict(_type='matrix',_complex=cplx,_size=size,_data=values)))
validate_tree(dict(_type='matrix',_complex=True,_size=[2,3,4],_data=list(range(48))))
refused('pending',lambda:verify_scene(p['scene']))
scene=deepcopy(p['scene'])
edit(scene,['o2:x:500'],choices)
verify_scene(scene)
for key in ('raw','sha256','report','accepted'):
    s=deepcopy(scene)
    if key in ['raw','sha256']:s['optics'][key]+=' '
    else:s['optics'][key].pop()
    refused('forged '+key,lambda:verify_scene(s))
with tempfile.TemporaryDirectory() as tmp:
    base=Path(tmp)
    file=base/'玻璃 示例.tubeproj'
    altered=deepcopy(scene)
    altered['nodes'][0]['transform']['translation_nm'][0]=1000
    refused('PML intrusion',lambda:Raster(altered,base))
    for g in ['../x','a/../../x','/etc/passwd','C:/a.stl','x:ads','a/..','absent.stl']:
        altered['nodes'][0].update(kind='mesh',geometry={'path':g,'sha256':'0'*64})
        file.write_bytes(encode(altered))
        refused('CAD '+g,lambda:inspect_file(file))
    (base/'absent.stl').write_bytes(b'bad')
    refused('CAD checksum',lambda:inspect_file(file))
    with file.open('wb') as f:f.truncate((8<<20)+1)
    refused('too large',lambda:inspect_file(file))
print(json.dumps(dict(case=sha(src.read_bytes()),passes=len(results),refusals=results),ensure_ascii=False,indent=2))
