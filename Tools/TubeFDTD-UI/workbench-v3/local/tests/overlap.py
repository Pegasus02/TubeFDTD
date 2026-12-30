"""v261 material ambiguity. Uses actual anonymized v261 snapshots in spec/fixtures/overlap.
Run with Python -I -B local/tests/overlap.py from the source archive, no solver required.
"""
import copy
import json
import math
from pathlib import Path
import sys

local = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(local))
from optics import MaterialConflict, material_conflicts, parse_exchange, verify_scene
from common import decode, encode

fixtures = local.parent/'spec/fixtures/overlap'
checked = []

def denied(name, data):
    p = parse_exchange(data)
    rows = [r for r in p['report'] if r['level']=='block']
    assert p['scene'] is None and {r['id'] for r in rows}=={'o2.overlap','o5.overlap'},rows
    assert all('o2 glass' in r['message'] and 'o5 inset' in r['message'] for r in rows)
    checked.append(name)

def accepted(name, doc):
    p=parse_exchange(encode(doc))
    assert p['scene'],p['report']
    s=p['scene']
    s['optics']['accepted']=[r['id'] for r in p['report'] if r['level']=='approx']
    verify_scene(s)
    checked.append(name)
    return s

def edited(name,s):
    try:
        verify_scene(s)
    except MaterialConflict as e:
        assert e.code=='MATERIAL_CONFLICT' and 'o2 glass' in str(e) and 'o5 inset' in str(e)
        checked.append(name)
    else:
        raise AssertionError(name)

docs={}
for case in ('tie','order6','reset'):
    raw=(fixtures/(case+'.json')).read_bytes()
    denied(case,raw)
    doc=decode(raw)
    doc['source']['file']='generic.fsp'
    denied('same filename '+case, encode(doc))
    docs[case]=doc
assert docs['tie']==docs['reset']

def variant():
    d=copy.deepcopy(docs['tie'])
    return d,d['objects']['_data'][-1]

d,i=variant()
i['props']['index']='1.5'
s=accepted('equal permittivity', d)
s['materials'][-1]['eps_r']=2.25+1e-13
s['nodes'][-1]['priority']=9999999
s['nodes'][-1]['visible']=False
edited('changed eps, hidden, different priority',s)
for pos in (1,-1):
    d=copy.deepcopy(docs['tie'])
    d['objects']['_data'][pos]['enabled']=0
    accepted('inactive '+str(pos),d)

d,i=variant()
i['props'].update({'x':500e-9,'x min':350e-9,'x max':650e-9})
separate=accepted('disjoint',d)
s=copy.deepcopy(separate)
node=s['nodes'][-1]
node['transform']['translation_nm'][0]=350
verify_scene(s)
checked.append('touching faces')
node['transform']['translation_nm'][0]-=0.001
edited('subcell penetration',s)
node['transform']['translation_nm'][0]=380
node['transform']['scale'][0]=1.4
edited('scaled penetration',s)

s=copy.deepcopy(separate)
node=s['nodes'][-1]
group=copy.deepcopy(node)
group.update(id='parent',kind='group',name='parent',geometry={},material=None,enabled=False)
# Local translation +500 rotates to +Y and cancels the group translation.
group['transform'].update(translation_nm=[0,-500,0],rotation_xyzw=[0,0,2,2])
node['parent']='parent'
s['nodes'].append(group)
verify_scene(s)
checked.append('disabled ancestor')
group['enabled']=True
edited('active parent with rotation',s)

s=copy.deepcopy(separate)
a,b=s['nodes']
b['transform']['translation_nm']=[0,0,0]
for n,r in ((a,400),(b,300)):
    n['kind']='hollow_tube'
    n['geometry']=dict(axis='Z',length_nm=400,center_nm=[0,0,0],outer_diameter_nm=r*2,wall_nm=100)
verify_scene(s)
checked.append('adjacent coaxial walls')
a['geometry']['wall_nm']=100.001
edited('subcell ring overlap',s)

s=copy.deepcopy(separate)
for x,n in enumerate(s['nodes']):
    n['geometry'].update(lo_nm=[-500,-20,-50],hi_nm=[500,20,50])
    n['transform'].update(translation_nm=[0,100*x,0],rotation_xyzw=[0,0,math.sin(math.pi/8),math.cos(math.pi/8)])
verify_scene(s)
checked.append('rotated boxes with overlapping world bounds but a separating axis')
s['nodes'][1]['transform']['translation_nm'][1]=25
edited('rotated boxes intersect',s)
print(json.dumps(dict(passes=len(checked),cases=checked),ensure_ascii=False,indent=2))
