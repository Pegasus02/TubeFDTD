use crate::{editor, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub fn demo() -> Value {
    serde_json::from_str(include_str!("../../spec/fixtures/editable.json")).unwrap()
}
pub fn blank() -> Value {
    let mut v = demo();
    v["nodes"] = json!([]);
    v["id"] = json!("untitled");
    v.as_object_mut().unwrap().remove("assembly");
    v["note"] = json!("用户工程，初始域、源和材料为示例参数");
    v
}
pub fn uuid() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("Windows RNG");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let n = format!("{:032x}", u128::from_be_bytes(b));
    format!(
        "{}-{}-{}-{}-{}",
        &n[..8],
        &n[8..12],
        &n[12..16],
        &n[16..20],
        &n[20..]
    )
}
pub fn sha(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
pub fn short(v: &Value) -> String {
    v.as_str().unwrap_or("—").chars().take(14).collect()
}
pub fn io(e: impl std::fmt::Display) -> String {
    e.to_string()
}
pub fn check(ok: bool, reason: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(reason.into())
    }
}
pub fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let m = fs::metadata(path).map_err(|e| {
        format!(
            "找不到 {}，请重新定位原件。{e}",
            path.file_name().unwrap_or_default().to_string_lossy()
        )
    })?;
    check(
        m.is_file() && m.len() <= limit,
        "文件过大或类型不正确，请分件后再试",
    )?;
    fs::read(path).map_err(io)
}
pub fn file_hash(path: &Path, expected: &str) -> Result<Vec<u8>> {
    let b = read(path, 128 << 20)?;
    check(
        sha(&b) == expected,
        "文件内容与原摘要不同，已阻止替换，请重新导入或恢复原件",
    )?;
    Ok(b)
}
pub fn doc(p: &Path) -> Result<Value> {
    parse(&read(p, 8 << 20)?)
}
pub fn parse(b: &[u8]) -> Result<Value> {
    // serde_json accepts duplicate object keys by default. Refuse ambiguous documents on ingress.
    use serde::{
        de::{self, MapAccess, SeqAccess, Visitor},
        Deserialize, Deserializer,
    };
    struct Unique;
    impl<'de> Deserialize<'de> for Unique {
        fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
            struct Walk;
            impl<'de> Visitor<'de> for Walk {
                type Value = Unique;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("JSON")
                }
                fn visit_map<M: MapAccess<'de>>(
                    self,
                    mut map: M,
                ) -> std::result::Result<Unique, M::Error> {
                    let mut keys = std::collections::HashSet::new();
                    while let Some(k) = map.next_key::<String>()? {
                        if !keys.insert(k) {
                            return Err(de::Error::custom("重复的 JSON 字段"));
                        }
                        map.next_value::<Unique>()?;
                    }
                    Ok(Unique)
                }
                fn visit_seq<S: SeqAccess<'de>>(
                    self,
                    mut a: S,
                ) -> std::result::Result<Unique, S::Error> {
                    while a.next_element::<Unique>()?.is_some() {}
                    Ok(Unique)
                }
                fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Unique, E> {
                    Ok(Unique)
                }
                fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Unique, E> {
                    Ok(Unique)
                }
                fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Unique, E> {
                    Ok(Unique)
                }
                fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Unique, E> {
                    Ok(Unique)
                }
                fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Unique, E> {
                    Ok(Unique)
                }
                fn visit_unit<E: de::Error>(self) -> std::result::Result<Unique, E> {
                    Ok(Unique)
                }
            }
            d.deserialize_any(Walk)
        }
    }
    serde_json::from_slice::<Unique>(b).map_err(io)?;
    serde_json::from_slice(b).map_err(io)
}
pub fn inside(root: &Path, name: &str) -> Result<PathBuf> {
    check(
        !name.is_empty()
            && name.split('/').all(|s| {
                !s.is_empty()
                    && !s.ends_with(['.', ' '])
                    && !s.contains(['\\', ':', '*', '?', '"', '<', '>', '|', '\0'])
            }),
        "仅支持工程内的相对路径，不能包含上级目录、盘符或链接",
    )?;
    let mut cur = root.to_owned();
    for part in name.split('/') {
        cur.push(part);
        if let Ok(m) = fs::symlink_metadata(&cur) {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                check(
                    m.file_attributes() & 0x400 == 0
                        || cur
                            .canonicalize()
                            .is_ok_and(|p| p.starts_with(root.canonicalize().unwrap_or_default())),
                    "文件链接越过工程目录",
                )?;
            }
            check(!m.is_symlink(), "请使用原件，工程中不允许符号链接")?;
        }
    }
    Ok(cur)
}
pub fn asset_path(root: &Path, manifest: &Path, rel: &str) -> Result<PathBuf> {
    let p = inside(manifest.parent().ok_or("缺少清单父目录")?, rel)?;
    if p.exists() {
        Ok(p)
    } else {
        inside(root, rel)
    }
}
pub fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let folder = path.parent().ok_or("缺少工程目录")?;
    fs::create_dir_all(folder).map_err(io)?;
    let mut f = NamedTempFile::new_in(folder).map_err(io)?;
    f.write_all(bytes).map_err(io)?;
    f.as_file_mut().sync_all().map_err(io)?;
    check(
        read(f.path(), bytes.len() as u64)? == bytes,
        "写入校验失败，保留原文件",
    )?;
    f.persist(path).map_err(io)?;
    Ok(())
}
pub fn protected(root: &Path) -> bool {
    root.ancestors().take(4).any(|dir| {
        [
            "result.json",
            "verification.json",
            "events.jsonl",
            "launch.lock",
        ]
        .iter()
        .any(|n| dir.join(n).exists())
            || dir.join("bundle/input.json").exists()
    })
}
pub fn immutable(path: &Path, bytes: &[u8]) -> Result<()> {
    if path.exists() {
        check(
            read(path, bytes.len() as u64)? == bytes,
            "目标文件已存在且内容不同，请选新目录",
        )
    } else {
        atomic(path, bytes)
    }
}
pub fn text(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(|| "缺少必填的文本字段".into())
}
pub fn objects(v: &Value) -> Result<&[Value]> {
    v.as_array()
        .map(|x| x.as_slice())
        .ok_or_else(|| "缺少列表字段".into())
}
pub fn write_json(p: &Path, v: &Value) -> Result<()> {
    atomic(p, &serde_json::to_vec_pretty(v).map_err(io)?)
}
pub fn geometry_key(g: &Value) -> String {
    let mut key = g.clone();
    if let Some(obj) = key.as_object_mut() {
        obj.remove("path");
    }
    sha(key.to_string().as_bytes())
}

#[derive(Clone)]
pub struct Asset {
    pub source: PathBuf,
    pub obj: Option<PathBuf>,
    pub meta: Value,
}
#[derive(Clone)]
pub struct Draft {
    pub scene: Value,
    pub selected: String,
    pub assets: HashMap<String, Asset>,
}
impl Draft {
    pub fn new(scene: Value) -> Self {
        let selected = scene["nodes"]
            .as_array()
            .and_then(|a| a.last())
            .and_then(|v| v["id"].as_str())
            .unwrap_or("@grid")
            .into();
        Self {
            scene,
            selected,
            assets: Default::default(),
        }
    }
    pub fn meshes(&self) -> HashMap<String, PathBuf> {
        self.scene["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|n| n["kind"] == "mesh")
            .filter_map(|n| {
                Some((
                    n["id"].as_str()?.to_owned(),
                    self.assets
                        .get(&geometry_key(&n["geometry"]))?
                        .obj
                        .clone()?,
                ))
            })
            .collect()
    }
    pub fn load(p: &Path) -> Result<Self> {
        Self::load_using(p, |_, msg| Err(msg))
    }
    fn load_using(
        p: &Path,
        mut recover: impl FnMut(&Path, String) -> Result<PathBuf>,
    ) -> Result<Self> {
        let scene = doc(p)?;
        check(
            scene["schema"] == tube_api::SCENE_SCHEMA,
            "未知工程版本，保留只读原件。旧版 A/B 请从结果打开",
        )?;
        editor::validate(&scene)?;
        let root = p.parent().ok_or("缺少工程目录")?;
        let mut draft = Self::new(scene);
        for n in objects(&draft.scene["nodes"])?
            .iter()
            .filter(|n| n["kind"] == "mesh")
        {
            let g = &n["geometry"];
            let key = geometry_key(g);
            let mut source = inside(root, text(&g["path"])?)?;
            let digest = text(&g["sha256"])?;
            if let Err(e) = file_hash(&source, digest) {
                source = recover(&source, e)?;
                file_hash(&source, digest)?;
            }
            let mp = inside(root, &format!("cache/{key}/object.json"))?;
            let mut a = Asset {
                source,
                obj: None,
                meta: Value::Null,
            };
            if mp.is_file() {
                a.meta = doc(&mp)?;
                let path = inside(root, &format!("cache/{key}/mesh.obj"))?;
                file_hash(&path, text(&a.meta["sha256"])?)?;
                a.obj = Some(path);
            }
            draft.assets.insert(key, a);
        }
        Ok(draft)
    }
    pub fn write(&self, root: &Path, overwrite: Option<&str>) -> Result<String> {
        editor::validate(&self.scene)?;
        check(!protected(root), "任务目录及输入快照为只读，请另存至新目录")?;
        let project = inside(root, "project.json")?;
        if let Some(h) = overwrite {
            file_hash(&project, h)?;
        } else {
            check(!project.exists(), "此工程已经存在，请另选新名称")?;
        }
        for n in objects(&self.scene["nodes"])?
            .iter()
            .filter(|n| n["kind"] == "mesh")
        {
            let g = &n["geometry"];
            let key = geometry_key(g);
            let a = self.assets.get(&key).ok_or("请重新导入缺失的三角网格")?;
            let b = file_hash(&a.source, text(&g["sha256"])?)?;
            let rel = text(&g["path"])?;
            check(
                rel.starts_with("assets/") || matches!(rel, "box.stl" | "tube.obj"),
                "外部资源需要重新导入到工程资产目录",
            )?;
            immutable(&inside(root, rel)?, &b)?;
            if let Some(obj) = &a.obj {
                let mesh = file_hash(obj, text(&a.meta["sha256"])?)?;
                immutable(&inside(root, &format!("cache/{key}/mesh.obj"))?, &mesh)?;
                write_json(&inside(root, &format!("cache/{key}/object.json"))?, &a.meta)?;
            }
        }
        let bytes = serde_json::to_vec_pretty(&self.scene).map_err(io)?;
        parse(&bytes)?;
        atomic(&project, &bytes)?;
        Ok(sha(&bytes))
    }
}

pub struct Book {
    pub draft: Draft,
    pub file: Option<(PathBuf, String)>,
    pub dirty: bool,
    pub undo: Vec<Draft>,
    pub redo: Vec<Draft>,
    pub epoch: u64,
}
impl Default for Book {
    fn default() -> Self {
        Self {
            draft: Draft::new(demo()),
            file: None,
            dirty: false,
            undo: vec![],
            redo: vec![],
            epoch: 0,
        }
    }
}
impl Book {
    pub fn replace(&mut self, draft: Draft, file: Option<(PathBuf, String)>) {
        *self = Self {
            draft,
            file,
            epoch: self.epoch + 1,
            ..Default::default()
        };
    }
    pub fn commit(&mut self, old: Draft, r: Result<()>) -> Result<bool> {
        if let Err(e) = r {
            self.draft = old;
            return Err(e);
        }
        if self.draft.scene == old.scene {
            return Ok(false);
        }
        if let Err(e) = editor::validate(&self.draft.scene) {
            self.draft = old;
            return Err(e);
        }
        self.changed(&old);
        self.undo.push(old);
        self.redo.clear();
        if self.undo.len() > 80 {
            self.undo.remove(0);
        }
        Ok(true)
    }
    pub fn travel(&mut self, redo: bool) -> bool {
        let other = if redo {
            self.redo.pop()
        } else {
            self.undo.pop()
        };
        if let Some(next) = other {
            let old = std::mem::replace(&mut self.draft, next);
            self.changed(&old);
            if redo {
                self.undo.push(old)
            } else {
                self.redo.push(old)
            }
            true
        } else {
            false
        }
    }
    fn changed(&mut self, old: &Draft) {
        self.draft.scene["revision"] = json!(old.scene["revision"]
            .as_u64()
            .unwrap_or(0)
            .saturating_add(1));
        self.epoch += 1;
        self.dirty = true;
    }
    pub fn save(&mut self, dir: Option<PathBuf>) -> Result<PathBuf> {
        let (folder, prev) = if let Some(p) = dir {
            (p, None)
        } else {
            let (path, h) = self.file.as_ref().ok_or("请先另存工程")?;
            (path.clone(), Some(h.as_str()))
        };
        let hash = self.draft.write(&folder, prev)?;
        self.file = Some((folder.clone(), hash));
        self.dirty = false;
        Ok(folder.join("project.json"))
    }
    #[cfg(test)]
    pub fn open(&mut self, p: &Path) -> Result<()> {
        self.open_using(p, |_, msg| Err(msg))
    }
    pub fn open_using(
        &mut self,
        p: &Path,
        mut locate: impl FnMut(&Path, String) -> Result<PathBuf>,
    ) -> Result<()> {
        let mut recovered = false;
        let d = Draft::load_using(p, |source, e| {
            recovered = true;
            locate(source, e)
        })?;
        let file = if !recovered
            && !protected(p.parent().unwrap())
            && p.file_name().is_some_and(|name| name == "project.json")
        {
            Some((p.parent().unwrap().to_owned(), sha(&read(p, 8 << 20)?)))
        } else {
            None
        };
        self.replace(d, file);
        Ok(())
    }
}
