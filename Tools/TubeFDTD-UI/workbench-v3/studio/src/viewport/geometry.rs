//! World-space display geometry. Material sampling remains the worker's job.
use super::*;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct V(pub [f64; 3]);
impl std::ops::Add for V {
    type Output = Self;
    fn add(self, b: Self) -> Self {
        Self(std::array::from_fn(|i| self[i] + b[i]))
    }
}
impl std::ops::Sub for V {
    type Output = Self;
    fn sub(self, b: Self) -> Self {
        Self(std::array::from_fn(|i| self[i] - b[i]))
    }
}
impl std::ops::Mul<f64> for V {
    type Output = Self;
    fn mul(self, f: f64) -> Self {
        Self(self.0.map(|v| v * f))
    }
}
impl std::ops::Index<usize> for V {
    type Output = f64;
    fn index(&self, i: usize) -> &Self::Output {
        &self.0[i]
    }
}
impl V {
    pub fn dot(self, b: Self) -> f64 {
        self[0] * b[0] + self[1] * b[1] + self[2] * b[2]
    }
    pub fn cross(self, b: Self) -> Self {
        Self([
            self[1] * b[2] - self[2] * b[1],
            self[2] * b[0] - self[0] * b[2],
            self[0] * b[1] - self[1] * b[0],
        ])
    }
    pub fn normal(self) -> Self {
        self * (1. / self.dot(self).sqrt().max(1e-20))
    }
    pub fn from_json(v: &Value, d: f64) -> Self {
        Self(std::array::from_fn(|i| v[i].as_f64().unwrap_or(d)))
    }
    pub fn unit(i: usize) -> Self {
        Self(std::array::from_fn(|j| if i == j { 1. } else { 0. }))
    }
    pub fn finite(self) -> bool {
        self.0.iter().all(|x| x.is_finite())
    }
}

#[derive(Clone, Copy)]
pub(super) struct Bounds {
    pub lo: V,
    pub hi: V,
}
impl Default for Bounds {
    fn default() -> Self {
        Self {
            lo: V([f64::INFINITY; 3]),
            hi: V([f64::NEG_INFINITY; 3]),
        }
    }
}
impl Bounds {
    pub fn points(&self) -> [V; 8] {
        std::array::from_fn(|i| {
            V(std::array::from_fn(|k| {
                if i & (1 << k) == 0 {
                    self.lo[k]
                } else {
                    self.hi[k]
                }
            }))
        })
    }
    fn extend(&mut self, v: V) {
        for i in 0..3 {
            self.lo.0[i] = self.lo[i].min(v[i]);
            self.hi.0[i] = self.hi[i].max(v[i]);
        }
    }
    pub fn center(&self) -> V {
        (self.lo + self.hi) * 0.5
    }
    pub fn size(&self) -> f64 {
        (self.hi - self.lo)
            .0
            .into_iter()
            .fold(0., f64::max)
            .max(1e-12)
    }
}

// Keep the full affine basis. Composing rotations with non-uniform parent
// scales can introduce shear, so decomposing a world transform as TRS loses data.
#[derive(Clone, Copy)]
struct Transform {
    columns: [V; 3],
    t: V,
}
impl Transform {
    fn identity() -> Self {
        Self {
            columns: std::array::from_fn(V::unit),
            t: V::default(),
        }
    }
    fn linear(self, p: V) -> V {
        self.columns[0] * p[0] + self.columns[1] * p[1] + self.columns[2] * p[2]
    }
    fn apply(self, p: V) -> V {
        self.linear(p) + self.t
    }
    fn compose(self, inner: Self) -> Self {
        Self {
            columns: inner.columns.map(|axis| self.linear(axis)),
            t: self.apply(inner.t),
        }
    }
    // For a *local* TRS, the inverse linear part is S^-1 R^T. Build both
    // directly from the unit quaternion before forming any parent products.
    fn local(v: &Value) -> (Self, Self) {
        let mut xyz = V::from_json(&v["rotation_xyzw"], 0.);
        let mut w = v["rotation_xyzw"][3].as_f64().unwrap_or(1.);
        let n = (xyz.dot(xyz) + w * w).sqrt();
        if n > 0. {
            xyz = xyz * (1. / n);
            w /= n;
        }
        let axes: [V; 3] = std::array::from_fn(|i| {
            let e = V::unit(i);
            let u = xyz.cross(e) * 2.;
            e + u * w + xyz.cross(u)
        });
        let t = V::from_json(&v["translation_nm"], 0.);
        let scale = V::from_json(&v["scale"], 1.);
        let forward = Self {
            columns: std::array::from_fn(|i| axes[i] * scale[i]),
            t,
        };
        let mut inverse = Self {
            columns: std::array::from_fn(|i| V(std::array::from_fn(|j| axes[j][i] / scale[j]))),
            t: V::default(),
        };
        inverse.t = inverse.linear(t) * -1.;
        (forward, inverse)
    }
}

type Face = [V; 3];
fn cuboid(b: Bounds) -> Vec<Face> {
    let p = b.points();
    [
        [0, 2, 3, 1],
        [4, 5, 7, 6],
        [0, 1, 5, 4],
        [2, 6, 7, 3],
        [0, 4, 6, 2],
        [1, 3, 7, 5],
    ]
    .into_iter()
    .flat_map(|[a, b, c, d]| [[p[a], p[b], p[c]], [p[c], p[d], p[a]]])
    .collect()
}

fn cylinder(g: &Value, hollow: bool) -> Result<Vec<Face>, String> {
    let a = match g["axis"].as_str() {
        Some("X") => 0,
        Some("Y") => 1,
        Some("Z") => 2,
        _ => return Err("缺少圆柱轴向".into()),
    };
    let u = V::unit((a + 1) % 3);
    let v = V::unit((a + 2) % 3);
    let r = g[if hollow {
        "outer_diameter_nm"
    } else {
        "diameter_nm"
    }]
    .as_f64()
    .unwrap_or(0.)
        * 0.5;
    let ri = if hollow {
        r - g["wall_nm"].as_f64().unwrap_or(0.)
    } else {
        0.
    };
    let c = V::from_json(&g["center_nm"], 0.);
    let l = g["length_nm"].as_f64().unwrap_or(0.);
    if r <= 0. || l <= 0. || (hollow && (ri <= 0. || ri >= r)) {
        return Err("请检查长度、外径与壁厚".into());
    }
    let half = V::unit(a) * (l * 0.5);
    const N: usize = 192;
    let ring = |i: usize| {
        let (s, t) = (std::f64::consts::TAU * ((i % N) as f64) / (N as f64)).sin_cos();
        let d = u * t + v * s;
        [
            c + d * r - half,
            c + d * r + half,
            c + d * ri - half,
            c + d * ri + half,
        ]
    };
    let mut f = Vec::with_capacity(N * 8);
    for i in 0..N {
        let [a, b, k, h] = ring(i);
        let [d, e, m, n] = ring(i + 1);
        f.extend([[a, d, e], [a, e, b], [a, k, d], [b, e, h]]);
        if hollow {
            f.extend([[k, m, d], [h, e, n], [k, h, n], [k, n, m]]);
        }
    }
    Ok(f)
}

/// Only normalized local OBJ meshes from the import service are accepted here.
/// Original STEP/STL/OBJ bytes are never guessed as nanometres.
fn triangles(path: &PathBuf) -> Result<Vec<Face>, String> {
    use std::io::{BufRead, BufReader};
    let file = std::fs::File::open(path).map_err(|_| "缺少预览网格，请重新转换")?;
    if file
        .metadata()
        .map_or(true, |m| m.len() > 256 * 1024 * 1024)
    {
        return Err("预览网格过大".into());
    }
    let mut pts = Vec::new();
    let mut out = Vec::new();
    for (i, line) in BufReader::new(file).lines().enumerate() {
        let err = || format!("预览网格第 {} 行损坏", i + 1);
        let line = line.map_err(|_| err())?;
        let mut parts = line.split('#').next().unwrap_or("").split_whitespace();
        match parts.next() {
            Some("v") => {
                let mut val = || {
                    parts
                        .next()
                        .ok_or_else(err)?
                        .parse::<f64>()
                        .map_err(|_| err())
                };
                let p = V([val()?, val()?, val()?]);
                if !p.finite() || pts.len() >= 3_000_000 {
                    return Err(err());
                }
                pts.push(p);
            }
            Some("f") => {
                let mut f = [V::default(); 3];
                for p in &mut f {
                    let idx = parts
                        .next()
                        .and_then(|s| s.split('/').next()?.parse::<i64>().ok())
                        .ok_or_else(err)?;
                    let j = if idx > 0 {
                        idx - 1
                    } else {
                        pts.len() as i64 + idx
                    };
                    *p = *pts.get(j as usize).ok_or_else(err)?;
                }
                if parts.next().is_some() || out.len() >= 1_000_000 {
                    return Err(err());
                }
                out.push(f);
            }
            _ => {}
        }
    }
    if out.is_empty() {
        return Err("预览网格没有三角面".into());
    }
    Ok(out)
}

pub(super) enum Expr {
    Leaf(usize),
    Union(Box<Expr>, Box<Expr>),
    Difference(Box<Expr>, Box<Expr>),
    Intersection(Box<Expr>, Box<Expr>),
}
impl Expr {
    // Match the conservative boxes in Raster.build. A cutter cannot enlarge
    // the left solid, and an intersection is contained in both operands.
    fn bounds(&self, pieces: &[Vec<Face>]) -> Result<Bounds, String> {
        match self {
            Self::Leaf(i) => {
                let mut b = Bounds::default();
                for p in pieces[*i].iter().flatten() {
                    b.extend(*p);
                }
                Ok(b)
            }
            Self::Difference(a, _) => a.bounds(pieces),
            Self::Union(a, b) => {
                let mut left = a.bounds(pieces)?;
                let right = b.bounds(pieces)?;
                left.extend(right.lo);
                left.extend(right.hi);
                Ok(left)
            }
            Self::Intersection(a, b) => {
                let mut left = a.bounds(pieces)?;
                let right = b.bounds(pieces)?;
                for i in 0..3 {
                    left.lo.0[i] = left.lo[i].max(right.lo[i]);
                    left.hi.0[i] = left.hi[i].min(right.hi[i]);
                    if left.lo[i] >= left.hi[i] {
                        return Err("布尔交集为空".into());
                    }
                }
                Ok(left)
            }
        }
    }
    pub fn inside(&self, occupied: &[bool]) -> bool {
        match self {
            Self::Leaf(i) => occupied[*i],
            Self::Union(a, b) => a.inside(occupied) || b.inside(occupied),
            Self::Difference(a, b) => a.inside(occupied) && !b.inside(occupied),
            Self::Intersection(a, b) => a.inside(occupied) && b.inside(occupied),
        }
    }
}

pub(super) struct Object {
    pub id: String,
    pub family: HashSet<String>,
    pub color: Color32,
    pub priority: i64,
    pub pieces: Vec<Vec<Face>>,
    pub expr: Expr,
    pub bounds: Bounds,
}
pub(super) fn pigment(mat: &str, tube: bool) -> Color32 {
    match mat {
        "" => rgb(213, 159, 95),
        "oxide" => rgb(169, 199, 232),
        "air" => rgb(236, 244, 252),
        "nitride" if tube => rgb(35, 181, 173),
        "nitride" => rgb(59, 98, 195),
        _ => {
            let h = mat
                .bytes()
                .fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize));
            [
                rgb(124, 105, 199),
                rgb(27, 144, 118),
                rgb(66, 130, 181),
                rgb(196, 98, 126),
                rgb(195, 148, 66),
            ][h % 5]
        }
    }
}
pub(super) struct Model {
    pub bounds: Bounds,
    pub objects: Vec<Object>,
    pub issues: Vec<String>,
}

struct Builder<'a> {
    nodes: HashMap<&'a str, &'a Value>,
    meshes: &'a HashMap<String, PathBuf>,
    path: HashSet<String>,
    family: HashSet<String>,
    pieces: Vec<Vec<Face>>,
    count: usize,
}
impl Builder<'_> {
    fn compile(
        &mut self,
        id: &str,
        outer: Transform,
        chain_visible: &mut bool,
    ) -> Result<Expr, String> {
        if self.path.len() >= 128 || !self.path.insert(id.into()) {
            return Err("布尔表达式循环或过深".into());
        }
        self.family.insert(id.into());
        let node = *self.nodes.get(id).ok_or("找不到布尔操作数")?;
        let kind = node["kind"].as_str().unwrap_or("");
        let mut current = node;
        let mut placement = Transform::local(&node["transform"]).0;
        let mut depth = 0;
        loop {
            if depth > self.nodes.len() {
                return Err("对象组循环".into());
            }
            if !current["visible"].as_bool().unwrap_or(true) {
                *chain_visible = false;
            }
            if let Some(p) = current["parent"].as_str() {
                self.family.insert(p.into());
                current = *self.nodes.get(p).ok_or("找不到父组")?;
                let (parent, inverse) = Transform::local(&current["transform"]);
                placement = parent.compose(placement);
                if kind == "boolean" {
                    // Each operand already has its own complete world placement.
                    // Move the operation B into world coordinates as P B P^-1,
                    // including when the operand lives in a different group.
                    placement = placement.compose(inverse);
                }
                depth += 1;
            } else {
                break;
            }
        }
        let g = &node["geometry"];
        let placement = outer.compose(placement);
        let result = if kind == "boolean" {
            // Operands retain their individual world transforms. Hiding an operand
            // must never punch an unintended hole into a Boolean result.
            let mut operand_visible = true;
            let a = Box::new(self.compile(
                g["operands"][0].as_str().unwrap_or(""),
                placement,
                &mut operand_visible,
            )?);
            let b = Box::new(self.compile(
                g["operands"][1].as_str().unwrap_or(""),
                placement,
                &mut operand_visible,
            )?);
            match g["op"].as_str() {
                Some("union") => Expr::Union(a, b),
                Some("difference") => Expr::Difference(a, b),
                Some("intersection") => Expr::Intersection(a, b),
                _ => return Err("未知布尔操作".into()),
            }
        } else {
            let mut f = match kind {
                "box" => cuboid(Bounds {
                    lo: V::from_json(&g["lo_nm"], 0.),
                    hi: V::from_json(&g["hi_nm"], 0.),
                }),
                "cylinder" | "hollow_tube" => cylinder(g, kind == "hollow_tube")?,
                "mesh" => triangles(self.meshes.get(id).ok_or("缺少预览网格，请重新转换")?)?,
                _ => return Err("无法显示该几何类型".into()),
            };
            if self.pieces.len() >= 4096 || self.count + f.len() > 2_000_000 {
                return Err("显示面数超限，请分件".into());
            }
            self.count += f.len();
            for pt in f.iter_mut().flatten() {
                *pt = placement.apply(*pt);
                if !pt.finite() {
                    return Err("坐标非有限".into());
                }
            }
            self.pieces.push(f);
            Expr::Leaf(self.pieces.len() - 1)
        };
        self.path.remove(id);
        Ok(result)
    }
}

impl Model {
    pub fn new(scene: &Value, meshes: &HashMap<String, PathBuf>) -> Self {
        let nodes = scene["nodes"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let consumed = nodes
            .iter()
            .filter_map(|n| n["geometry"]["operands"].as_array())
            .flatten()
            .filter_map(Value::as_str)
            .collect::<HashSet<_>>();
        let mut builder = Builder {
            nodes: nodes
                .iter()
                .filter_map(|n| Some((n["id"].as_str()?, n)))
                .collect(),
            meshes,
            path: HashSet::new(),
            family: HashSet::new(),
            pieces: Vec::new(),
            count: 0,
        };
        let mut result = Self {
            objects: Vec::new(),
            bounds: Bounds::default(),
            issues: Vec::new(),
        };
        for node in nodes {
            let id = node["id"].as_str().unwrap_or("");
            let kind = node["kind"].as_str().unwrap_or("");
            if consumed.contains(id)
                || kind == "group"
                || !node["visible"].as_bool().unwrap_or(true)
            {
                continue;
            }
            builder.path.clear();
            builder.family.clear();
            builder.pieces.clear();
            let mut visible = true;
            match builder.compile(id, Transform::identity(), &mut visible) {
                Ok(expr) if visible => {
                    let bounds = match expr.bounds(&builder.pieces) {
                        Ok(b) => b,
                        Err(e) => {
                            result.issues.push(format!("{id} · {e}"));
                            continue;
                        }
                    };
                    result.bounds.extend(bounds.lo);
                    result.bounds.extend(bounds.hi);
                    let is_tube = kind == "hollow_tube" || id == "tube";
                    let color = pigment(node["material"].as_str().unwrap_or(""), is_tube);
                    result.objects.push(Object {
                        id: id.into(),
                        family: std::mem::take(&mut builder.family),
                        color,
                        priority: node["priority"].as_i64().unwrap_or(0),
                        pieces: std::mem::take(&mut builder.pieces),
                        expr,
                        bounds,
                    });
                }
                Ok(_) => {}
                Err(e) => result.issues.push(format!("{id} · {e}")),
            }
        }
        result.objects.sort_by_key(|o| o.priority);
        if result.objects.is_empty() {
            result.bounds = Domain::new(scene).bounds();
        }
        result
    }
}
