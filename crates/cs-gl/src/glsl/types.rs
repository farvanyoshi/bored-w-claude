//! The types of GLSL ES.

use std::sync::Arc as Rc;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Base {
    Float,
    Int,
    Uint,
    Bool,
}

/// What a sampler reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Sampler {
    pub shape: Shape,
    pub base: Base,
    /// Compares with a depth texture.
    pub shadow: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Shape {
    D2,
    Cube,
    D3,
    Array,
}

#[derive(Debug, PartialEq)]
pub struct Struct {
    pub name: Rc<str>,
    pub fields: Vec<(Rc<str>, Ty)>,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Ty {
    Void,
    /// Columns and rows: a vector has one column.
    Num(Base, u8, u8),
    Sampler(Sampler),
    Struct(Rc<Struct>),
    Array(Rc<Ty>, u32),
}

pub const FLOAT: Ty = Ty::Num(Base::Float, 1, 1);
pub const INT: Ty = Ty::Num(Base::Int, 1, 1);
pub const BOOL: Ty = Ty::Num(Base::Bool, 1, 1);

impl Ty {
    pub fn vec(base: Base, n: usize) -> Ty {
        Ty::Num(base, 1, n as u8)
    }

    /// The type with this name.
    pub fn named(n: &str) -> Option<Ty> {
        use Base::*;
        let size = |s: &str| match s {
            "2" => Some(2),
            "3" => Some(3),
            "4" => Some(4),
            _ => None,
        };
        Some(match n {
            "void" => Ty::Void,
            "float" => FLOAT,
            "int" => INT,
            "uint" => Ty::Num(Uint, 1, 1),
            "bool" => BOOL,
            _ => {
                for (p, b) in [
                    ("vec", Float),
                    ("ivec", Int),
                    ("uvec", Uint),
                    ("bvec", Bool),
                ] {
                    if let Some(s) = n.strip_prefix(p) {
                        return Some(Ty::Num(b, 1, size(s)?));
                    }
                }
                if let Some(s) = n.strip_prefix("mat") {
                    let (c, r) = s.split_once('x').unwrap_or((s, s));
                    return Some(Ty::Num(Float, size(c)?, size(r)?));
                }
                let (base, s) = match n.as_bytes().first()? {
                    b'i' => (Int, &n[1..]),
                    b'u' => (Uint, &n[1..]),
                    _ => (Float, n),
                };
                let s = s.strip_prefix("sampler")?;
                let (s, shadow) = match s.strip_suffix("Shadow") {
                    Some(s) => (s, true),
                    None => (s, false),
                };
                let shape = match s {
                    "2D" => Shape::D2,
                    "Cube" => Shape::Cube,
                    "3D" if !shadow => Shape::D3,
                    "2DArray" => Shape::Array,
                    _ => return None,
                };
                if shadow && base != Float {
                    return None;
                }
                Ty::Sampler(Sampler {
                    shape,
                    base,
                    shadow,
                })
            }
        })
    }

    /// The kind of its numbers.
    pub fn base(&self) -> Base {
        match self {
            Ty::Num(b, ..) => *b,
            Ty::Array(t, _) => t.base(),
            _ => Base::Float,
        }
    }

    /// Single numbers in a value of this type.
    pub fn size(&self) -> usize {
        match self {
            Ty::Void => 0,
            Ty::Num(_, c, r) => *c as usize * *r as usize,
            Ty::Sampler(_) => 1,
            Ty::Struct(s) => s
                .fields
                .iter()
                .fold(0, |n, (_, t)| t.size().saturating_add(n)),
            Ty::Array(t, n) => t.size().saturating_mul(*n as usize),
        }
    }

    pub fn has_sampler(&self) -> bool {
        match self {
            Ty::Sampler(_) => true,
            Ty::Struct(s) => s.fields.iter().any(|(_, t)| t.has_sampler()),
            Ty::Array(t, _) => t.has_sampler(),
            _ => false,
        }
    }

    pub fn name(&self) -> String {
        match self {
            Ty::Void => "void".into(),
            Ty::Num(b, 1, 1) => format!("{b:?}").to_lowercase(),
            Ty::Num(b, 1, n) => {
                let p = match b {
                    Base::Float => "",
                    Base::Int => "i",
                    Base::Uint => "u",
                    Base::Bool => "b",
                };
                format!("{p}vec{n}")
            }
            Ty::Num(_, c, r) if c == r => format!("mat{c}"),
            Ty::Num(_, c, r) => format!("mat{c}x{r}"),
            Ty::Sampler(_) => "sampler".into(),
            Ty::Struct(s) => s.name.to_string(),
            Ty::Array(t, n) => format!("{}[{n}]", t.name()),
        }
    }

    /// The number WebGL has for the type.
    pub fn gl(&self) -> u32 {
        match self {
            Ty::Num(b, 1, r) => {
                let i = *r as u32 - 1;
                match (b, i) {
                    (Base::Float, 0) => 0x1406,
                    (Base::Int, 0) => 0x1404,
                    (Base::Uint, 0) => 0x1405,
                    (Base::Bool, 0) => 0x8b56,
                    (Base::Float, _) => 0x8b50 + i - 1,
                    (Base::Int, _) => 0x8b53 + i - 1,
                    (Base::Uint, _) => 0x8dc6 + i - 1,
                    (Base::Bool, _) => 0x8b57 + i - 1,
                }
            }
            Ty::Num(_, c, r) => match (c, r) {
                (2, 2) => 0x8b5a,
                (3, 3) => 0x8b5b,
                (4, 4) => 0x8b5c,
                (2, 3) => 0x8b65,
                (2, _) => 0x8b66,
                (3, 2) => 0x8b67,
                (3, _) => 0x8b68,
                (_, 2) => 0x8b69,
                _ => 0x8b6a,
            },
            Ty::Sampler(s) => {
                let k = match s.base {
                    Base::Float => 0,
                    Base::Int => 8,
                    _ => 16,
                };
                match (s.shape, s.shadow) {
                    (Shape::D2, true) => 0x8b62,
                    (Shape::Cube, true) => 0x8dc5,
                    (_, true) => 0x8dc4,
                    (Shape::D2, _) if k == 0 => 0x8b5e,
                    (Shape::D3, _) if k == 0 => 0x8b5f,
                    (Shape::Cube, _) if k == 0 => 0x8b60,
                    (Shape::Array, _) if k == 0 => 0x8dc1,
                    (Shape::D2, _) => 0x8dc2 + k,
                    (Shape::D3, _) => 0x8dc3 + k,
                    (Shape::Cube, _) => 0x8dc4 + k,
                    (Shape::Array, _) => 0x8dc7 + k,
                }
            }
            _ => 0,
        }
    }
}
