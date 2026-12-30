//! Which names a method takes, and what the context says about itself.

use super::*;

/// The names of `pixelStorei`: which version has them, and what they start
/// with.
pub(super) fn storage(name: u32) -> Option<(u32, i32)> {
    Some(match name {
        0x0cf5 | 0x0d05 => (1, 4),
        0x9240 | 0x9241 => (1, 0),
        0x9243 => (1, 0x9244),
        0x0cf2..=0x0cf4 | 0x0d02..=0x0d04 | 0x806d | 0x806e => (2, 0),
        _ => return None,
    })
}

impl Gl {
    /// Has the script asked for the extension? What WebGL 2 took over it
    /// has.
    pub(super) fn ext(&self, name: &str) -> bool {
        self.version == 2 || self.extensions.iter().any(|e| e == name)
    }

    /// Are the names among the arguments ones the method takes?
    pub(super) fn known(&self, m: M, a: &Args) -> bool {
        use M::*;
        let new = self.version == 2;
        let equation = |v| {
            matches!(v, 0x8006 | 0x800a | 0x800b)
                || matches!(v, 0x8007 | 0x8008) && self.ext("EXT_blend_minmax")
        };
        let source = |v| matches!(v, 0 | 1 | 0x300..=0x308 | 0x8001..=0x8004);
        let target = |v| source(v) && (new || v != 0x308);
        let compare = |v| matches!(v, 0x200..=0x207);
        let face = |v| matches!(v, 0x404 | 0x405 | 0x408);
        let op = |v| matches!(v, 0 | 0x1e00..=0x1e03 | 0x150a | 0x8507 | 0x8508);
        let buffer = |v| match v {
            0x8892 | 0x8893 => true,
            0x8a11 | 0x8f36 | 0x8f37 | 0x88eb | 0x88ec | 0x8c8e => new,
            _ => false,
        };
        let texture = |v| matches!(v, 0xde1 | 0x8513) || new && matches!(v, 0x806f | 0x8c1a);
        let frame = |v| v == 0x8d40 || new && matches!(v, 0x8ca8 | 0x8ca9);
        match m {
            enable | disable | isEnabled => match a.u(0) {
                0xb44 | 0xb71 | 0xb90 | 0xbd0 | 0xbe2 | 0xc11 | 0x8037 | 0x809e | 0x80a0 => true,
                0x8c89 => new,
                _ => false,
            },
            blendEquation => equation(a.u(0)),
            blendEquationSeparate => equation(a.u(0)) && equation(a.u(1)),
            blendFunc => source(a.u(0)) && target(a.u(1)),
            blendFuncSeparate => (0..4).all(|i| match i % 2 {
                0 => source(a.u(i)),
                _ => target(a.u(i)),
            }),
            depthFunc | stencilFunc => compare(a.u(0)),
            stencilFuncSeparate => face(a.u(0)) && compare(a.u(1)),
            stencilOp => (0..3).all(|i| op(a.u(i))),
            stencilOpSeparate => face(a.u(0)) && (1..4).all(|i| op(a.u(i))),
            stencilMaskSeparate | cullFace => face(a.u(0)),
            frontFace => matches!(a.u(0), 0x900 | 0x901),
            bufferData => {
                let usage = a.u(2);
                let old = matches!(usage, 0x88e0 | 0x88e4 | 0x88e8);
                let more = matches!(usage, 0x88e1 | 0x88e2 | 0x88e5 | 0x88e6 | 0x88e9 | 0x88ea);
                buffer(a.u(0)) && (old || new && more)
            }
            bindBuffer | bufferSubData | getBufferSubData => buffer(a.u(0)),
            copyBufferSubData => buffer(a.u(0)) && buffer(a.u(1)),
            getBufferParameter => buffer(a.u(0)) && matches!(a.u(1), 0x8764 | 0x8765),
            bindTexture | generateMipmap | getTexParameter => texture(a.u(0)),
            texParameteri | texParameterf => {
                texture(a.u(0))
                    && (new || matches!(a.u(1), 0x2800..=0x2803))
                    && value_known(a.u(1), a.u(2))
            }
            texStorage2D => matches!(a.u(0), 0xde1 | 0x8513),
            texStorage3D => matches!(a.u(0), 0x806f | 0x8c1a),
            samplerParameteri | samplerParameterf => value_known(a.u(1), a.u(2)),
            pixelStorei => storage(a.u(0)).is_some_and(|s| s.0 <= self.version),
            hint => {
                let slopes = a.u(0) == 0x8b8b && self.ext("OES_standard_derivatives");
                (a.u(0) == 0x8192 && !new || a.u(0) == 0x8192 || slopes)
                    && matches!(a.u(1), 0x1100..=0x1102)
            }
            bindFramebuffer
            | checkFramebufferStatus
            | invalidateFramebuffer
            | invalidateSubFramebuffer => frame(a.u(0)),
            framebufferRenderbuffer => frame(a.u(0)) && a.u(2) == 0x8d41 && self.point(a.u(1)),
            framebufferTexture2D => {
                let t = a.u(2);
                frame(a.u(0)) && self.point(a.u(1)) && matches!(t, 0xde1 | 0x8515..=0x851a)
            }
            framebufferTextureLayer => frame(a.u(0)) && self.point(a.u(1)),
            getFramebufferAttachmentParameter => frame(a.u(0)),
            bindRenderbuffer
            | renderbufferStorage
            | renderbufferStorageMultisample
            | getRenderbufferParameter => a.u(0) == 0x8d41,
            _ => true,
        }
    }

    /// Does `name` name a place of a framebuffer that pictures go to?
    fn point(&self, name: u32) -> bool {
        match name {
            0x8d00 | 0x8d20 | 0x821a | 0x8ce0 => true,
            0x8ce1..=0x8ce3 => self.ext("WEBGL_draw_buffers"),
            _ => false,
        }
    }

    /// Bits of depth and stencil of what is drawn on.
    pub(super) fn planes(&self) -> [bool; 2] {
        match &self.draw_to {
            None => [self.wants.depth, self.wants.stencil],
            Some(f) => {
                let f = f.data.borrow();
                [&f.depth, &f.stencil].map(|p| !matches!(p, Attached::None))
            }
        }
    }

    pub(super) fn parameter(&mut self, name: u32) -> Ret {
        let object = |o: Option<Object>| o.map_or(Ret::Null, Ret::Object);
        let nums = |k, v: &[f64]| Ret::Nums(k, v.to_vec());
        let ints = |v: &[i32]| Ret::Nums('i', v.iter().map(|v| *v as f64).collect());
        let num = |v: u32| Ret::Num(v as f64);
        let new = self.version == 2;
        if let Some((version, default)) = storage(name) {
            if version <= self.version {
                let v = self.option(name, default);
                return match name {
                    0x9240 | 0x9241 => Ret::Bool(v != 0),
                    _ => Ret::Num(v as f64),
                };
            }
        }
        if let 0x0b92..=0x0b98 | 0x8800..=0x8803 | 0x8ca3..=0x8ca5 = name {
            let s = &self.stencil[(name >= 0x8800) as usize];
            return match name {
                0x0b92 | 0x8800 => num(s.func),
                0x0b93 | 0x8ca4 => num(s.mask),
                0x0b94 | 0x8801 => num(s.ops[0]),
                0x0b95 | 0x8802 => num(s.ops[1]),
                0x0b96 | 0x8803 => num(s.ops[2]),
                0x0b97 | 0x8ca3 => Ret::Num(s.value as f64),
                _ => num(s.write),
            };
        }
        let texture = |t: u32| object(self.texture(t).map(Object::Texture));
        let buffer = |t: u32| object(self.buffer(t).map(Object::Buffer));
        let vendor = self.extensions.iter().any(|e| e.ends_with("renderer_info"));
        match name {
            0x1f00 => return Ret::Str("cellsurf".into()),
            0x1f01 => return Ret::Str("cellsurf software renderer".into()),
            0x9245 if vendor => return Ret::Str("cellsurf".into()),
            0x9246 if vendor => return Ret::Str("cellsurf software renderer".into()),
            0x1f02 if new => return Ret::Str("WebGL 2.0 (cellsurf)".into()),
            0x1f02 => return Ret::Str("WebGL 1.0 (cellsurf)".into()),
            0x8b8c if new => return Ret::Str("WebGL GLSL ES 3.00 (cellsurf)".into()),
            0x8b8c => return Ret::Str("WebGL GLSL ES 1.0 (cellsurf)".into()),
            0x0d33 | 0x851c | 0x84e8 => return num(MAX_SIDE),
            0x8872 | 0x8b4c | 0x8869 | 0x8dfc => return num(16),
            0x8b4d => return num(UNITS as u32),
            0x8dfb | 0x8dfd => return num(1024),
            0x0d3a => return ints(&[8192, 8192]),
            0x846d => return nums('f', &[1.0, 1024.0]),
            0x846e => return nums('f', &[1.0, 1.0]),
            0x0d50 => return num(8),
            0x0d52..=0x0d57 => {
                let [depth, stencil] = self.planes();
                let has = match &self.draw_to {
                    None => [true, true, true, self.wants.alpha],
                    Some(f) => f.data.borrow().colors[0]
                        .about()
                        .map_or([false; 4], |f| f.0.has),
                };
                return num(match name {
                    0x0d56 if depth => 24,
                    0x0d57 if stencil => 8,
                    0x0d52..=0x0d55 if has[(name - 0x0d52) as usize] => 8,
                    _ => 0,
                });
            }
            0x80a8 | 0x80a9 => return num(0),
            0x80aa => return Ret::Num(self.coverage.0 as f64),
            0x80ab => return Ret::Bool(self.coverage.1),
            0x8b9a | 0x8b9b => {
                return match self.read_kind() {
                    Some(k) => num(if name == 0x8b9b { k.0 } else { k.1 }),
                    None => {
                        self.fail(OPERATION);
                        Ret::Null
                    }
                }
            }
            0x86a3 => return nums('u', &[]),
            0x0ba2 => return ints(&self.viewport),
            0x0c10 => return ints(&self.scissor),
            0x0c22 => return nums('f', &self.clear.0.map(f64::from)),
            0x8005 => return nums('f', &self.blend.color.map(f64::from)),
            0x0c23 => return nums('b', &self.mask.map(|b| b as u8 as f64)),
            0x0b70 => return nums('f', &self.range.map(f64::from)),
            0x0b72 => return Ret::Bool(self.depth.1),
            0x0b74 => return num(self.depth.0),
            0x0b73 => return Ret::Num(self.clear.1 as f64),
            0x0b91 => return Ret::Num(self.clear.2 as f64),
            0x0b45 => return num(self.cull),
            0x0b46 => return num(self.front),
            0x0b21 => return Ret::Num(self.line as f64),
            0x8038 => return Ret::Num(self.offset[0] as f64),
            0x2a00 => return Ret::Num(self.offset[1] as f64),
            0x8192 => return num(self.option(name, 0x1100) as u32),
            0x8b8b if self.ext("OES_standard_derivatives") => {
                return num(self.option(name, 0x1100) as u32)
            }
            0x84e0 => return num(self.unit as u32 + 0x84c0),
            0x8894 => return buffer(0x8892),
            0x8895 => return buffer(0x8893),
            0x8b8d => return object(self.program.clone().map(Object::Program)),
            0x8ca6 => return object(self.draw_to.clone().map(Object::Framebuffer)),
            0x8ca7 => return object(self.renderbuffer.clone().map(Object::Renderbuffer)),
            0x8069 => return texture(0xde1),
            0x8514 => return texture(0x8513),
            0x85b5 if self.ext("OES_vertex_array_object") => {
                return match Rc::ptr_eq(&self.vao, &self.own_vao) {
                    true => Ret::Null,
                    false => Ret::Object(Object::Vao(self.vao.clone())),
                }
            }
            0x80c8 => return num(self.blend.dst[0]),
            0x80c9 => return num(self.blend.src[0]),
            0x80ca => return num(self.blend.dst[1]),
            0x80cb => return num(self.blend.src[1]),
            0x8009 => return num(self.blend.eq[0]),
            0x883d => return num(self.blend.eq[1]),
            0xb44 | 0xb71 | 0xb90 | 0xbe2 | 0xbd0 | 0xc11 | 0x8037 | 0x809e | 0x80a0 => {
                return Ret::Bool(self.on(name))
            }
            0x8824 | 0x8cdf if self.ext("WEBGL_draw_buffers") => return num(4),
            0x8825..=0x8834 if self.ext("WEBGL_draw_buffers") => {
                let i = (name - 0x8825) as usize;
                return num(match &self.draw_to {
                    None if i == 0 && self.screen_draw => 0x405,
                    None => 0,
                    Some(f) => match &f.data.borrow().draw {
                        Some(d) => d.get(i).copied().unwrap_or(0),
                        None if i == 0 => 0x8ce0,
                        None => 0,
                    },
                });
            }
            _ => {}
        }
        if new {
            match name {
                0x8073 => return num(MAX_SIDE),
                0x88ff => return num(256),
                0x8b49 | 0x8b4a => return num(4096),
                0x8b4b | 0x9122 | 0x9125 => return num(64),
                0x8d57 => return num(4),
                0x8a2f | 0x8a2e => return num(24),
                0x8a2b | 0x8a2d => return num(12),
                0x8a30 => return num(65536),
                // (the uniforms beside blocks, and those in them)
                0x8a31 | 0x8a33 => return num(4096 + 12 * 65536 / 4),
                0x8a34 => return num(256),
                0x80e8 | 0x80e9 => return num(1 << 20),
                0x8d6b => return num(u32::MAX - 1),
                0x84fd => return num(2),
                0x8904 => return Ret::Num(-8.0),
                0x8905 => return num(7),
                0x9111 | 0x9247 => return num(0),
                0x8c80 | 0x8c8b => return num(4),
                0x8c8a => return num(64),
                0x8caa => return object(self.read_from.clone().map(Object::Framebuffer)),
                0x806a => return texture(0x806f),
                0x8c1d => return texture(0x8c1a),
                0x8919 => {
                    let s = self.samplers[self.unit].clone();
                    return object(s.map(Object::Sampler));
                }
                0x8a28 => return buffer(0x8a11),
                0x8c8f => return buffer(0x8c8e),
                0x8f36 | 0x8f37 => return buffer(name),
                0x88ed => return buffer(0x88eb),
                0x88ef => return buffer(0x88ec),
                0x0c02 => {
                    return num(match &self.read_from {
                        Some(f) => f.data.borrow().read,
                        None => self.screen_read,
                    })
                }
                0x8c89 => return Ret::Bool(self.on(name)),
                0x8e23 | 0x8e24 => {
                    let f = self.feedback.data.borrow();
                    return Ret::Bool(if name == 0x8e23 { f.paused } else { f.on });
                }
                0x8e25 => {
                    return match Rc::ptr_eq(&self.feedback, &self.own_feedback) {
                        true => Ret::Null,
                        false => Ret::Object(Object::Feedback(self.feedback.clone())),
                    }
                }
                _ => {}
            }
        }
        self.fail(ENUM);
        Ret::Null
    }
}
