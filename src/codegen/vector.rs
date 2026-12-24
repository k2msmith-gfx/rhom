//! Code for vectors, quaternions, matrices, arrays, images and `for` loops.
//!
//! A vector, quaternion or matrix of known type is an LLVM vector of `f32`s,
//! and what is done to it is compiled inline. A matrix is its columns one
//! after another. An array or an image of known type is the address of its
//! object (`graphics::ArrayObj`, `graphics::ImageObj`).

use super::*;
use inkwell::intrinsics::Intrinsic;
use inkwell::types::VectorType;
use inkwell::values::{FloatValue, VectorValue};

fn number(t: Ty) -> bool {
    matches!(t, Ty::Int | Ty::Float)
}

impl<'c, 'g> Codegen<'c, 'g> {
    fn vt(&self, n: u32) -> VectorType<'c> {
        self.f32t.vec_type(n)
    }

    /// Load a vector from memory that holds its floats one after another.
    pub(super) fn load_floats(&self, ptr: PointerValue<'c>, ty: Ty) -> R<BasicValueEnum<'c>> {
        let v = self.b.build_load(self.lty(ty), ptr, "floats")?;
        if let Some(load) = v.as_instruction_value() {
            let _ = load.set_alignment(4);
        }
        Ok(v)
    }

    fn store_floats(&self, ptr: PointerValue<'c>, v: BasicValueEnum<'c>) -> R<()> {
        let _ = self.b.build_store(ptr, v)?.set_alignment(4);
        Ok(())
    }

    /// A number as an `f32`.
    fn f32_of(&self, tv: TV<'c>) -> R<FloatValue<'c>> {
        let x = self.coerce(tv, Ty::Float, "", Pos::default())?.into_float_value();
        Ok(self.b.build_float_trunc(x, self.f32t, "f32")?)
    }

    /// A part of a vector as a `float`.
    fn wide(&self, x: FloatValue<'c>) -> R<TV<'c>> {
        Ok(TV { ty: Ty::Float, v: self.b.build_float_ext(x, self.f64t, "f64")?.into() })
    }

    fn mask(&self, indices: &[u32]) -> VectorValue<'c> {
        let i32t = self.ctx.i32_type();
        VectorType::const_vector(&indices.iter().map(|i| i32t.const_int(*i as u64, false)).collect::<Vec<_>>())
    }

    /// Parts of `a` followed by `b`, chosen by index.
    fn shuffle(&self, a: VectorValue<'c>, b: VectorValue<'c>, indices: &[u32]) -> R<VectorValue<'c>> {
        Ok(self.b.build_shuffle_vector(a, b, self.mask(indices), "parts")?)
    }

    fn pick(&self, a: VectorValue<'c>, indices: &[u32]) -> R<VectorValue<'c>> {
        self.shuffle(a, a.get_type().get_undef(), indices)
    }

    fn splat(&self, x: FloatValue<'c>, n: u32) -> R<VectorValue<'c>> {
        let one = self.b.build_insert_element(self.vt(n).get_undef(), x, self.ctx.i32_type().const_zero(), "one")?;
        self.pick(one, &vec![0; n as usize])
    }

    fn part(&self, v: VectorValue<'c>, i: u32) -> R<FloatValue<'c>> {
        Ok(self.b.build_extract_element(v, self.ctx.i32_type().const_int(i as u64, false), "part")?.into_float_value())
    }

    /// Several vectors as one, each after the one before.
    fn join(&self, parts: &[VectorValue<'c>]) -> R<VectorValue<'c>> {
        let mut all = parts[0];
        for next in &parts[1..] {
            let (have, more) = (all.get_type().get_size(), next.get_type().get_size());
            // Both sides of a shuffle have one size, so the shorter is padded first.
            let padded = self.pick(*next, &(0..have).map(|i| i.min(more - 1)).collect::<Vec<_>>())?;
            all = self.shuffle(all, padded, &(0..have + more).collect::<Vec<_>>())?;
        }
        Ok(all)
    }

    /// An LLVM intrinsic such as `llvm.sqrt`, on floats or on vectors of floats.
    pub(super) fn llvm(&self, name: &str, args: &[BasicValueEnum<'c>]) -> R<BasicValueEnum<'c>> {
        let missing = || Diagnostic::new(format!("internal compiler error: no intrinsic {name}"), Pos::default());
        let f = Intrinsic::find(name).ok_or_else(missing)?.get_declaration(&self.module, &[args[0].get_type()]).ok_or_else(missing)?;
        let args: Vec<BasicMetadataValueEnum> = args.iter().map(|a| (*a).into()).collect();
        Ok(self.b.build_call(f, &args, "m")?.try_as_basic_value().unwrap_basic())
    }

    fn sum(&self, v: VectorValue<'c>) -> R<FloatValue<'c>> {
        let mut total = self.part(v, 0)?;
        for i in 1..v.get_type().get_size() {
            total = self.b.build_float_add(total, self.part(v, i)?, "sum")?;
        }
        Ok(total)
    }

    fn dot(&self, a: VectorValue<'c>, b: VectorValue<'c>) -> R<FloatValue<'c>> {
        self.sum(self.b.build_float_mul(a, b, "products")?)
    }

    fn cross(&self, a: VectorValue<'c>, b: VectorValue<'c>) -> R<VectorValue<'c>> {
        let left = self.b.build_float_mul(self.pick(a, &[1, 2, 0])?, self.pick(b, &[2, 0, 1])?, "l")?;
        let right = self.b.build_float_mul(self.pick(a, &[2, 0, 1])?, self.pick(b, &[1, 2, 0])?, "r")?;
        Ok(self.b.build_float_sub(left, right, "cross")?)
    }

    fn length(&self, v: VectorValue<'c>) -> R<FloatValue<'c>> {
        Ok(self.llvm("llvm.sqrt", &[self.dot(v, v)?.into()])?.into_float_value())
    }

    fn scaled(&self, v: VectorValue<'c>, k: FloatValue<'c>) -> R<VectorValue<'c>> {
        Ok(self.b.build_float_mul(v, self.splat(k, v.get_type().get_size())?, "scaled")?)
    }

    /// A matrix of size `n` times a vector of `n` parts.
    fn mat_vec(&self, n: u32, m: VectorValue<'c>, v: VectorValue<'c>) -> R<VectorValue<'c>> {
        let mut total = None;
        for c in 0..n {
            let column = self.pick(m, &(c * n..c * n + n).collect::<Vec<_>>())?;
            let term = self.scaled(column, self.part(v, c)?)?;
            total = Some(match total {
                Some(t) => self.b.build_float_add(t, term, "sum")?,
                None => term,
            });
        }
        Ok(total.unwrap())
    }

    /// A value that is either of the vector type `shape` or a number, as a vector of that type.
    fn spread(&self, tv: TV<'c>, shape: Ty) -> R<VectorValue<'c>> {
        if tv.ty == shape { Ok(tv.v.into_vector_value()) } else { self.splat(self.f32_of(tv)?, shape.floats()) }
    }

    fn arithmetic(&self, op: &str, x: VectorValue<'c>, y: VectorValue<'c>) -> R<VectorValue<'c>> {
        Ok(match op {
            "+" => self.b.build_float_add(x, y, "add")?,
            "-" => self.b.build_float_sub(x, y, "sub")?,
            "*" => self.b.build_float_mul(x, y, "mul")?,
            _ => self.b.build_float_div(x, y, "div")?,
        })
    }

    /// An operator where a side is a vector, quaternion or matrix of known type.
    /// `None` if it is decided when the code runs, or not defined at all.
    pub(super) fn vector_binary(&mut self, op: &str, a: TV<'c>, b: TV<'c>, _pos: Pos) -> R<Option<TV<'c>>> {
        let done = |ty: Ty, v: VectorValue<'c>| Ok(Some(TV { ty, v: v.into() }));
        if matches!(op, "==" | "!=") && a.ty == b.ty {
            let (x, y) = (a.v.into_vector_value(), b.v.into_vector_value());
            let same = self.b.build_float_compare(FloatPredicate::OEQ, x, y, "same")?;
            let bits = self.ctx.custom_width_int_type(std::num::NonZeroU32::new(a.ty.floats()).unwrap()).unwrap();
            let packed = self.b.build_bit_cast(same, bits, "packed")?.into_int_value();
            let predicate = if op == "==" { IntPredicate::EQ } else { IntPredicate::NE };
            return Ok(Some(TV { ty: Ty::Bool, v: self.b.build_int_compare(predicate, packed, bits.const_all_ones(), "cmp")?.into() }));
        }
        if !matches!(op, "+" | "-" | "*" | "/") {
            return Ok(None);
        }
        match (a.ty, b.ty) {
            (Ty::Mat(n), Ty::Mat(m)) if n == m && op == "*" => {
                let (x, y) = (a.v.into_vector_value(), b.v.into_vector_value());
                let n = n as u32;
                let columns = (0..n).map(|c| self.mat_vec(n, x, self.pick(y, &(c * n..c * n + n).collect::<Vec<_>>())?)).collect::<R<Vec<_>>>()?;
                done(a.ty, self.join(&columns)?)
            }
            (Ty::Mat(n), Ty::Vec(m)) if n == m && op == "*" => done(b.ty, self.mat_vec(n as u32, a.v.into_vector_value(), b.v.into_vector_value())?),
            (Ty::Quat, Ty::Quat) if op == "*" => {
                let (p, q) = (a.v.into_vector_value(), b.v.into_vector_value());
                let (pv, qv) = (self.pick(p, &[0, 1, 2])?, self.pick(q, &[0, 1, 2])?);
                let (pw, qw) = (self.part(p, 3)?, self.part(q, 3)?);
                let v = self.b.build_float_add(self.b.build_float_add(self.scaled(qv, pw)?, self.scaled(pv, qw)?, "v")?, self.cross(pv, qv)?, "v")?;
                let w = self.b.build_float_sub(self.b.build_float_mul(pw, qw, "ww")?, self.dot(pv, qv)?, "w")?;
                let wide = self.pick(v, &[0, 1, 2, 0])?;
                done(Ty::Quat, self.b.build_insert_element(wide, w, self.ctx.i32_type().const_int(3, false), "quat")?)
            }
            (Ty::Quat, Ty::Vec(3)) if op == "*" => {
                let (q, v) = (a.v.into_vector_value(), b.v.into_vector_value());
                let u = self.pick(q, &[0, 1, 2])?;
                let t = self.scaled(self.cross(u, v)?, self.f32t.const_float(2.0))?;
                let turned = self.b.build_float_add(v, self.scaled(t, self.part(q, 3)?)?, "turned")?;
                done(b.ty, self.b.build_float_add(turned, self.cross(u, t)?, "turned")?)
            }
            // A matrix or a quaternion is not divided by another, nor multiplied part by part.
            (Ty::Mat(_), other) | (other, Ty::Mat(_)) if other.floats() > 0 && matches!(op, "*" | "/") => Ok(None),
            (Ty::Quat, other) | (other, Ty::Quat) if other.floats() > 0 && matches!(op, "*" | "/") => Ok(None),
            (x, y) if x == y => done(x, self.arithmetic(op, a.v.into_vector_value(), b.v.into_vector_value())?),
            (shape, other) if shape.floats() > 0 && number(other) => done(shape, self.arithmetic(op, a.v.into_vector_value(), self.spread(b, shape)?)?),
            (other, shape) if number(other) && (matches!(shape, Ty::Vec(_)) || op != "/") => {
                done(shape, self.arithmetic(op, self.spread(a, shape)?, b.v.into_vector_value())?)
            }
            _ => Ok(None),
        }
    }

    /// `v.xy`, `c.rgb`, `q.w`
    pub(super) fn swizzle(&mut self, object: TV<'c>, name: &str, pos: Pos) -> R<TV<'c>> {
        let n = object.ty.floats() as usize;
        let v = object.v.into_vector_value();
        match gfx::swizzle(n, name) {
            Some(parts) if parts.len() == 1 => self.wide(self.part(v, parts[0])?),
            Some(parts) if object.ty != Ty::Quat => Ok(TV { ty: Ty::Vec(parts.len() as u8), v: self.pick(v, &parts)?.into() }),
            Some(_) => Err(Diagnostic::new(format!("a quat has no part `{name}`"), pos).hint("its parts are x, y, z and w, one at a time")),
            None => {
                let (msg, hint) = gfx::no_swizzle(object.ty.kind(), n, name);
                Err(Diagnostic::new(msg, pos).hint(hint))
            }
        }
    }

    /// A copy of a vector with the parts that `name` selects replaced.
    pub(super) fn with_swizzle(&mut self, object: TV<'c>, name: &str, new: TV<'c>, value_pos: Pos, pos: Pos) -> R<TV<'c>> {
        let n = object.ty.floats() as usize;
        let v = object.v.into_vector_value();
        let Some(parts) = gfx::swizzle(n, name) else {
            let (msg, hint) = gfx::no_swizzle(object.ty.kind(), n, name);
            return Err(Diagnostic::new(msg, pos).hint(hint));
        };
        if (1..parts.len()).any(|i| parts[..i].contains(&parts[i])) {
            return Err(Diagnostic::new(format!("`{name}` names a part twice, so it cannot be assigned"), pos).hint("name each part once, as in `.xy`"));
        }
        let i32t = self.ctx.i32_type();
        let changed = if parts.len() == 1 {
            let x = self.coerce(new, Ty::Float, &format!("`.{name}`"), value_pos)?.into_float_value();
            let x = self.b.build_float_trunc(x, self.f32t, "f32")?;
            self.b.build_insert_element(v, x, i32t.const_int(parts[0] as u64, false), "changed")?
        } else {
            let new = self.coerce(new, Ty::Vec(parts.len() as u8), &format!("`.{name}`"), value_pos)?.into_vector_value();
            let mut changed = v;
            for (from, to) in parts.iter().enumerate() {
                changed = self.b.build_insert_element(changed, self.part(new, from as u32)?, i32t.const_int(*to as u64, false), "changed")?;
            }
            changed
        };
        Ok(TV { ty: object.ty, v: changed.into() })
    }

    /// A call of a built-in function on values of known types, compiled inline. `None` if it is not one of those.
    pub(super) fn intrinsic(&mut self, name: &str, args: &[TV<'c>], _pos: Pos) -> R<Option<TV<'c>>> {
        let types: Vec<Ty> = args.iter().map(|a| a.ty).collect();
        let numbers = types.iter().all(|t| number(*t));
        let float = |cg: &Self, i: usize| -> R<FloatValue<'c>> { Ok(cg.coerce(args[i], Ty::Float, "", Pos::default())?.into_float_value()) };
        let a_float = |v: BasicValueEnum<'c>| Ok(Some(TV { ty: Ty::Float, v }));
        // The vector type among the arguments, if they are all of it or numbers.
        let shape = types.iter().copied().find(|t| t.floats() > 0).filter(|s| matches!(s, Ty::Vec(_)) && types.iter().all(|t| t == s || number(*t)));
        let vector = |i: usize| args[i].v.into_vector_value();

        Ok(match (name, &types[..]) {
            ("sqrt" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "exp" | "log" | "floor" | "ceil" | "round", [t]) if number(*t) => {
                return a_float(self.llvm(&format!("llvm.{name}"), &[float(self, 0)?.into()])?);
            }
            ("sqrt" | "floor" | "ceil" | "abs", [Ty::Vec(_)]) => {
                let which = if name == "abs" { "llvm.fabs".to_string() } else { format!("llvm.{name}") };
                Some(TV { ty: types[0], v: self.llvm(&which, &[args[0].v])? })
            }
            ("pow" | "atan2", [_, _]) if numbers => return a_float(self.llvm(&format!("llvm.{name}"), &[float(self, 0)?.into(), float(self, 1)?.into()])?),
            ("radians" | "degrees", [_]) if numbers => {
                let k = if name == "radians" { std::f64::consts::PI / 180.0 } else { 180.0 / std::f64::consts::PI };
                return a_float(self.b.build_float_mul(float(self, 0)?, self.f64t.const_float(k), name)?.into());
            }
            ("float", [_]) if numbers => return a_float(float(self, 0)?.into()),
            ("random", []) => {
                let r = self.rt(crate::random::rhom_random as *const () as usize, &[])?;
                return a_float(self.b.build_bit_cast(self.bits(r)?, self.f64t, "random")?);
            }
            ("random", [Ty::Int, Ty::Int]) => {
                self.mark(_pos)?;
                let r = self.rt(crate::random::rhom_random_int as *const () as usize, &[args[0].v.into_int_value(), args[1].v.into_int_value()])?;
                Some(TV { ty: Ty::Int, v: self.bits(self.check(r)?)?.into() })
            }
            ("int", [Ty::Int]) => Some(args[0]),
            // A str never changes, so `str` of one may give the same object.
            ("str", [Ty::Str]) => Some(args[0]),
            ("str", [Ty::Int]) => {
                let text = self.rt(rt::rhom_int_str as *const () as usize, &[args[0].v.into_int_value()])?;
                Some(TV { ty: Ty::Str, v: self.bits(text)?.into() })
            }
            ("str", [Ty::Float]) => {
                let bits = self.b.build_bit_cast(args[0].v, self.i64t, "bits")?.into_int_value();
                let text = self.rt(rt::rhom_float_str as *const () as usize, &[bits])?;
                Some(TV { ty: Ty::Str, v: self.bits(text)?.into() })
            }
            ("abs", [Ty::Int]) => {
                let x = args[0].v.into_int_value();
                let negative = self.b.build_int_compare(IntPredicate::SLT, x, self.int(0), "negative")?;
                Some(TV { ty: Ty::Int, v: self.b.build_select(negative, self.b.build_int_neg(x, "neg")?, x, "abs")? })
            }
            ("abs", [Ty::Float]) => return a_float(self.llvm("llvm.fabs", &[args[0].v])?),
            ("min" | "max", [Ty::Int, Ty::Int]) => {
                let (x, y) = (args[0].v.into_int_value(), args[1].v.into_int_value());
                let predicate = if name == "min" { IntPredicate::SLT } else { IntPredicate::SGT };
                Some(TV { ty: Ty::Int, v: self.b.build_select(self.b.build_int_compare(predicate, x, y, "first")?, x, y, name)? })
            }
            ("min" | "max", [_, _]) if numbers => {
                let (x, y) = (float(self, 0)?, float(self, 1)?);
                return a_float(self.llvm(&format!("llvm.{name}num"), &[x.into(), y.into()])?);
            }
            ("min" | "max", [_, _]) if shape.is_some() => {
                let shape = shape.unwrap();
                let (x, y) = (self.spread(args[0], shape)?, self.spread(args[1], shape)?);
                Some(TV { ty: shape, v: self.llvm(&format!("llvm.{name}num"), &[x.into(), y.into()])? })
            }
            ("clamp", [_, _, _]) if numbers => {
                let low = self.llvm("llvm.maxnum", &[float(self, 0)?.into(), float(self, 1)?.into()])?;
                return a_float(self.llvm("llvm.minnum", &[low, float(self, 2)?.into()])?);
            }
            ("clamp", [_, _, _]) if shape.is_some() => {
                let shape = shape.unwrap();
                let low = self.llvm("llvm.maxnum", &[self.spread(args[0], shape)?.into(), self.spread(args[1], shape)?.into()])?;
                Some(TV { ty: shape, v: self.llvm("llvm.minnum", &[low, self.spread(args[2], shape)?.into()])? })
            }
            ("mix", [_, _, _]) if numbers => {
                let (x, y, t) = (float(self, 0)?, float(self, 1)?, float(self, 2)?);
                let step = self.b.build_float_mul(self.b.build_float_sub(y, x, "span")?, t, "step")?;
                return a_float(self.b.build_float_add(x, step, "mix")?.into());
            }
            ("mix", [_, _, _]) if shape.is_some() => {
                let shape = shape.unwrap();
                let (x, y, t) = (self.spread(args[0], shape)?, self.spread(args[1], shape)?, self.spread(args[2], shape)?);
                let step = self.b.build_float_mul(self.b.build_float_sub(y, x, "span")?, t, "step")?;
                Some(TV { ty: shape, v: self.b.build_float_add(x, step, "mix")?.into() })
            }
            ("smoothstep", [_, _, _]) if numbers => {
                let (e0, e1, x) = (float(self, 0)?, float(self, 1)?, float(self, 2)?);
                let raw = self.b.build_float_div(self.b.build_float_sub(x, e0, "above")?, self.b.build_float_sub(e1, e0, "span")?, "raw")?;
                let low = self.llvm("llvm.maxnum", &[raw.into(), self.f64t.const_zero().into()])?;
                let t = self.llvm("llvm.minnum", &[low, self.f64t.const_float(1.0).into()])?.into_float_value();
                let curve = self.b.build_float_sub(self.f64t.const_float(3.0), self.b.build_float_mul(self.f64t.const_float(2.0), t, "2t")?, "curve")?;
                return a_float(self.b.build_float_mul(self.b.build_float_mul(t, t, "tt")?, curve, "smoothstep")?.into());
            }
            ("vec2" | "vec3" | "vec4", _) if !args.is_empty() && types.iter().all(|t| number(*t) || matches!(t, Ty::Vec(_))) => {
                let n: u32 = name[3..].parse().unwrap();
                let given: u32 = types.iter().map(|t| t.floats().max(1)).sum();
                let v = match &types[..] {
                    [t] if number(*t) => self.splat(self.f32_of(args[0])?, n)?,
                    // A longer vector is cut short.
                    [Ty::Vec(m)] if *m as u32 >= n => self.pick(vector(0), &(0..n).collect::<Vec<_>>())?,
                    _ if given == n => {
                        let mut v = self.vt(n).get_undef();
                        let mut at = 0;
                        for arg in args {
                            let parts = match arg.ty {
                                Ty::Vec(m) => (0..m as u32).map(|i| self.part(arg.v.into_vector_value(), i)).collect::<R<Vec<_>>>()?,
                                _ => vec![self.f32_of(*arg)?],
                            };
                            for x in parts {
                                v = self.b.build_insert_element(v, x, self.ctx.i32_type().const_int(at, false), "v")?;
                                at += 1;
                            }
                        }
                        v
                    }
                    // The wrong number of parts: the built-in reports it.
                    _ => return Ok(None),
                };
                Some(TV { ty: Ty::Vec(n as u8), v: v.into() })
            }
            ("quat", [_, _, _, _]) if numbers => {
                let mut v = self.vt(4).get_undef();
                for (i, arg) in args.iter().enumerate() {
                    v = self.b.build_insert_element(v, self.f32_of(*arg)?, self.ctx.i32_type().const_int(i as u64, false), "q")?;
                }
                Some(TV { ty: Ty::Quat, v: v.into() })
            }
            ("dot", [Ty::Vec(n), Ty::Vec(m)]) if n == m => Some(self.wide(self.dot(vector(0), vector(1))?)?),
            ("cross", [Ty::Vec(3), Ty::Vec(3)]) => Some(TV { ty: Ty::Vec(3), v: self.cross(vector(0), vector(1))?.into() }),
            ("length", [Ty::Vec(_) | Ty::Quat]) => Some(self.wide(self.length(vector(0))?)?),
            ("distance", [Ty::Vec(n), Ty::Vec(m)]) if n == m => Some(self.wide(self.length(self.b.build_float_sub(vector(0), vector(1), "between")?)?)?),
            ("normalize", [Ty::Vec(_) | Ty::Quat]) => {
                let v = vector(0);
                let length = self.splat(self.length(v)?, v.get_type().get_size())?;
                Some(TV { ty: types[0], v: self.b.build_float_div(v, length, "unit")?.into() })
            }
            ("reflect", [Ty::Vec(n), Ty::Vec(m)]) if n == m => {
                let (i, normal) = (vector(0), vector(1));
                let twice = self.b.build_float_mul(self.f32t.const_float(2.0), self.dot(normal, i)?, "twice")?;
                Some(TV { ty: types[0], v: self.b.build_float_sub(i, self.scaled(normal, twice)?, "reflected")?.into() })
            }
            ("refract", [Ty::Vec(n), Ty::Vec(m), t]) if n == m && number(*t) => {
                let (i, normal, eta) = (vector(0), vector(1), self.f32_of(args[2])?);
                let one = self.f32t.const_float(1.0);
                let d = self.dot(normal, i)?;
                let inside = self.b.build_float_sub(one, self.b.build_float_mul(d, d, "dd")?, "inside")?;
                let k = self.b.build_float_sub(one, self.b.build_float_mul(self.b.build_float_mul(eta, eta, "ee")?, inside, "ee")?, "k")?;
                let root = self.llvm("llvm.sqrt", &[k.into()])?.into_float_value();
                let along = self.b.build_float_add(self.b.build_float_mul(eta, d, "ed")?, root, "along")?;
                let bent = self.b.build_float_sub(self.scaled(i, eta)?, self.scaled(normal, along)?, "bent")?;
                // No refracted ray when k is negative: the light is reflected inside.
                let none = self.b.build_float_compare(FloatPredicate::OLT, k, self.f32t.const_zero(), "none")?;
                Some(TV { ty: types[0], v: self.b.build_select(none, self.vt(*n as u32).const_zero(), bent, "refracted")? })
            }
            _ => None,
        })
    }

    // Arrays

    /// The value of a `let` or `var`. An array literal takes its element type from the declaration.
    pub(super) fn let_value(&mut self, value: &Expr, declared: Option<Ty>) -> R<TV<'c>> {
        match (&value.kind, declared) {
            (ExprKind::Array(items), Some(Ty::Array(elem))) => self.array_literal(items, Some(*elem)),
            (ExprKind::Map(pairs), Some(Ty::Map(types))) => self.map_literal(pairs, Some(*types)),
            _ => self.expr(value),
        }
    }

    /// `["a": 1, "b": 2]`. Without a declared type, the keys' type and the
    /// values' are each one type if every one has it, and `any` if not.
    pub(super) fn map_literal(&mut self, pairs: &[(Expr, Expr)], want: Option<(Ty, Ty)>) -> R<TV<'c>> {
        let mut values = Vec::new();
        for (k, v) in pairs {
            values.push(self.expr(k)?);
            values.push(self.expr(v)?);
        }
        let one = |types: Vec<Ty>| match types.first() {
            None => Ty::Any,
            Some(first) if types.iter().all(|t| t == first) => *first,
            Some(_) if types.iter().all(|t| number(*t)) => Ty::Float,
            Some(_) => Ty::Any,
        };
        let (key, value) = want.unwrap_or_else(|| (one(values.iter().step_by(2).map(|v| v.ty).collect()), one(values.iter().skip(1).step_by(2).map(|v| v.ty).collect())));
        let types = crate::map::types_of(key, value);
        let array = self.values(&values)?;
        self.mark(pairs.first().map_or(Pos::default(), |p| p.0.pos))?;
        let made = self.check(self.rt(crate::map::rhom_map as *const () as usize, &[self.addr(types), self.int(pairs.len() as u64), self.to_int(array)?])?)?;
        Ok(TV { ty: Ty::Map(types), v: self.bits(made)?.into() })
    }

    /// `[a, b, c]`
    pub(super) fn array_literal(&mut self, items: &[Expr], want: Option<Ty>) -> R<TV<'c>> {
        let mut values = self.exprs(items)?;
        // Against a declared element type, each item is checked where it is written.
        if let Some(elem) = want.filter(|e| *e != Ty::Any) {
            let what = format!("an element of {}", array_of(elem).kind().a());
            for (v, item) in values.iter_mut().zip(items) {
                *v = TV { ty: elem, v: self.coerce(*v, elem, &what, item.pos)? };
            }
        }
        let types: Vec<Ty> = values.iter().map(|v| v.ty).collect();
        // Known when every item's type is: one type, or numbers, which are floats if any is.
        let elem = match (want, types.first()) {
            (Some(elem), _) => Some(elem),
            (None, None) => Some(Ty::Any),
            (None, Some(_)) if types.contains(&Ty::Any) => None,
            (None, Some(first)) if types.iter().all(|t| t == first) => Some(*first),
            (None, Some(_)) if types.iter().all(|t| number(*t)) => Some(Ty::Float),
            (None, Some(_)) => Some(Ty::Any),
        };
        let array = self.values(&values)?;
        let elem_addr = match elem {
            Some(elem) => {
                let Ty::Array(kept) = array_of(elem) else { unreachable!() };
                self.addr(kept)
            }
            // The run time looks at the values.
            None => self.int(0),
        };
        let made = self.check(self.rt(gfx::rhom_array as *const () as usize, &[elem_addr, self.int(values.len() as u64), self.to_int(array)?])?)?;
        Ok(match elem {
            Some(elem) => TV { ty: array_of(elem), v: self.bits(made)?.into() },
            None => any(made),
        })
    }

    /// `[float](n, 0.0)`
    pub(super) fn array_filled(&mut self, elem: Ty, args: &[TV<'c>], pos: Pos) -> R<TV<'c>> {
        if args.len() > 2 {
            return Err(Diagnostic::new(format!("an array is made with a length and a value for every element, but this gives {} values", args.len()), pos)
                .hint(format!("write `[{0}](n, value)`, or `[{0}]()` for an empty array", elem.name())));
        }
        let Ty::Array(kept) = array_of(elem) else { unreachable!() };
        let none = self.none();
        let [n_tag, n_bits] = self.words(self.boxed(*args.first().unwrap_or(&none))?)?;
        let [f_tag, f_bits] = self.words(self.boxed(*args.get(1).unwrap_or(&none))?)?;
        self.mark(pos)?;
        let made = self.rt(gfx::rhom_array_filled as *const () as usize, &[self.addr(kept), self.int(args.len() as u64), n_tag, n_bits, f_tag, f_bits])?;
        Ok(TV { ty: array_of(elem), v: self.bits(self.check(made)?)?.into() })
    }

    /// Leave with an error unless `i` is from 0 to `len - 1`. `what` is 0 for an array, 1 for a vector, 2 for a matrix.
    fn bounds(&self, i: IntValue<'c>, len: IntValue<'c>, what: u64, pos: Pos) -> R<()> {
        // Compared without sign, so that a negative index is out of range too.
        let inside = self.b.build_int_compare(IntPredicate::ULT, i, len, "inside")?;
        let outside = self.split(inside, "in_range", "out_of_range")?;
        let ok = self.here();
        self.at(outside);
        self.rt(gfx::rhom_out_of_range as *const () as usize, &[i, len, self.loc_with(pos, what)])?;
        self.ret_error()?;
        self.at(ok);
        Ok(())
    }

    /// An index as an int.
    fn index_value(&self, tv: TV<'c>, pos: Pos) -> R<IntValue<'c>> {
        Ok(self.coerce(tv, Ty::Int, "an index", pos)?.into_int_value())
    }

    /// The address of element `i` of an array, after checking that there is one.
    fn element(&self, array: IntValue<'c>, i: IntValue<'c>, elem: Ty, pos: Pos) -> R<PointerValue<'c>> {
        let object = self.to_ptr(array)?;
        let len = self.b.build_load(self.i64t, self.word(object, 1)?, "len")?.into_int_value();
        self.bounds(i, len, 0, pos)?;
        let data = self.load_ptr(object)?;
        let offset = self.b.build_int_mul(i, self.int(elem.stride() as u64), "offset")?;
        Ok(unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), data, &[offset], "element")? })
    }

    fn load_element(&self, at: PointerValue<'c>, elem: Ty) -> R<TV<'c>> {
        let v = match elem {
            Ty::Bool => {
                let byte = self.b.build_load(self.ctx.i8_type(), at, "byte")?.into_int_value();
                self.b.build_int_compare(IntPredicate::NE, byte, self.ctx.i8_type().const_zero(), "b")?.into()
            }
            ty if ty.floats() > 0 => self.load_floats(at, ty)?,
            ty => self.b.build_load(self.lty(ty), at, "element")?,
        };
        Ok(TV { ty: elem, v })
    }

    /// `a[i]` where the type of `a` says what that means. `None` if it is found out when the code runs.
    pub(super) fn index(&mut self, object: TV<'c>, at: &[Expr], indices: &[TV<'c>], pos: Pos) -> R<Option<TV<'c>>> {
        let constant = |i: usize| match at.get(i).map(|e| &e.kind) {
            Some(ExprKind::Int(n)) => Some(*n),
            _ => None,
        };
        Ok(match (object.ty, indices) {
            (Ty::Array(elem), [i]) => {
                let i = self.index_value(*i, at[0].pos)?;
                let place = self.element(object.v.into_int_value(), i, *elem, pos)?;
                Some(self.load_element(place, *elem)?)
            }
            (Ty::Vec(_) | Ty::Quat, [i]) => {
                let n = object.ty.floats() as u64;
                let i = self.index_value(*i, at[0].pos)?;
                self.bounds(i, self.int(n), 1, pos)?;
                let part = self.b.build_extract_element(object.v.into_vector_value(), i, "part")?.into_float_value();
                Some(self.wide(part)?)
            }
            (Ty::Mat(n), [c, r]) => {
                let n = n as u64;
                let (c, r) = (self.index_value(*c, at[0].pos)?, self.index_value(*r, at[1].pos)?);
                self.bounds(c, self.int(n), 2, pos)?;
                self.bounds(r, self.int(n), 2, pos)?;
                let i = self.b.build_int_add(self.b.build_int_mul(c, self.int(n), "column")?, r, "i")?;
                let part = self.b.build_extract_element(object.v.into_vector_value(), i, "part")?.into_float_value();
                Some(self.wide(part)?)
            }
            // A column, where the compiler can see which.
            (Ty::Mat(n), [_]) if constant(0).is_some_and(|c| (0..n as i64).contains(&c)) => {
                let (c, n) = (constant(0).unwrap() as u32, n as u32);
                Some(TV { ty: Ty::Vec(n as u8), v: self.pick(object.v.into_vector_value(), &(c * n..c * n + n).collect::<Vec<_>>())?.into() })
            }
            (Ty::Image, [x, y]) => {
                let (x, y) = (self.index_value(*x, at[0].pos)?, self.index_value(*y, at[1].pos)?);
                let out = self.alloca(self.vt(4), "pixel")?;
                self.check(self.rt(gfx::rhom_pixel_get as *const () as usize, &[object.v.into_int_value(), x, y, self.to_int(out)?, self.loc(pos)])?)?;
                Some(TV { ty: Ty::Vec(4), v: self.b.build_load(self.vt(4), out, "pixel")? })
            }
            (Ty::Map((_, value)), [k]) => {
                let [tag, bits] = self.words(self.boxed(*k)?)?;
                self.mark(pos)?;
                let found = self.check(self.rt(crate::map::rhom_map_get as *const () as usize, &[object.v.into_int_value(), tag, bits])?)?;
                // A struct or none.
                Some(match value {
                    Ty::Struct(def) | Ty::Maybe(def) => TV { ty: Ty::Maybe(def), v: self.bits(found)?.into() },
                    _ => any(found),
                })
            }
            (Ty::Map(_), _) => {
                return Err(Diagnostic::new(format!("a map is looked up with one key, but this gives {}", indices.len()), pos).hint("write `m[key]`; for a key of two parts use a tuple, `m[(x, y)]`"))
            }
            // A str's character is found when the code runs.
            (Ty::Str, [_]) => None,
            (Ty::Int | Ty::Float | Ty::Bool | Ty::Str, _) => {
                return Err(Diagnostic::new(format!("this is {}, which cannot be indexed", object.ty.kind().a()), pos).hint("arrays, strs, maps, vectors, matrices and images can be indexed"))
            }
            _ => None,
        })
    }

    /// `a[i] = v` where the type of `a` says what that means; `root` is the expression `a`.
    /// False if what it means is found out when the code runs.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn index_assign(&mut self, root: &Expr, object: TV<'c>, at: &[Expr], indices: &[TV<'c>], v: TV<'c>, value_pos: Pos, pos: Pos) -> R<bool> {
        match (object.ty, indices) {
            (Ty::Array(elem), [i]) => {
                let v = self.coerce(v, *elem, &format!("an element of {}", object.ty.kind().a()), value_pos)?;
                let i = self.index_value(*i, at[0].pos)?;
                let place = self.element(object.v.into_int_value(), i, *elem, pos)?;
                match *elem {
                    Ty::Bool => {
                        self.b.build_store(place, self.b.build_int_z_extend(v.into_int_value(), self.ctx.i8_type(), "byte")?)?;
                    }
                    ty if ty.floats() > 0 => self.store_floats(place, v)?,
                    _ => {
                        self.b.build_store(place, v)?;
                    }
                }
                Ok(true)
            }
            (Ty::Image, [x, y]) if matches!(v.ty, Ty::Vec(3) | Ty::Vec(4)) => {
                let (x, y) = (self.index_value(*x, at[0].pos)?, self.index_value(*y, at[1].pos)?);
                let rgba = match v.ty {
                    // A colour without alpha is opaque.
                    Ty::Vec(3) => self.shuffle(v.v.into_vector_value(), VectorType::const_vector(&[self.f32t.const_float(1.0); 3]), &[0, 1, 2, 3])?,
                    _ => v.v.into_vector_value(),
                };
                let slot = self.alloca(self.vt(4), "pixel")?;
                self.b.build_store(slot, rgba)?;
                self.check(self.rt(gfx::rhom_pixel_set as *const () as usize, &[object.v.into_int_value(), x, y, self.to_int(slot)?, self.loc(pos)])?)?;
                Ok(true)
            }
            (Ty::Map(types), [k]) => {
                let what = format!("a value of {}", object.ty.kind().a());
                let v = self.coerce(v, types.1, &what, value_pos)?;
                let [v_tag, v_bits] = self.words(self.boxed(TV { ty: types.1, v })?)?;
                let [k_tag, k_bits] = self.words(self.boxed(*k)?)?;
                self.mark(pos)?;
                self.check(self.rt(crate::map::rhom_map_set as *const () as usize, &[object.v.into_int_value(), k_tag, k_bits, v_tag, v_bits])?)?;
                Ok(true)
            }
            // A vector is a value: the variable is given a copy with the part changed.
            (Ty::Vec(_) | Ty::Quat, [_]) | (Ty::Mat(_), [_, _]) => {
                self.assignable(root, pos)?;
                let x = self.coerce(v, Ty::Float, "a part of a vector", value_pos)?.into_float_value();
                let x = self.b.build_float_trunc(x, self.f32t, "f32")?;
                let i = match (object.ty, indices) {
                    (Ty::Mat(n), [c, r]) => {
                        let n = self.int(n as u64);
                        let (c, r) = (self.index_value(*c, at[0].pos)?, self.index_value(*r, at[1].pos)?);
                        self.bounds(c, n, 2, pos)?;
                        self.bounds(r, n, 2, pos)?;
                        self.b.build_int_add(self.b.build_int_mul(c, n, "column")?, r, "i")?
                    }
                    _ => {
                        let i = self.index_value(indices[0], at[0].pos)?;
                        self.bounds(i, self.int(object.ty.floats() as u64), 1, pos)?;
                        i
                    }
                };
                let changed = self.b.build_insert_element(object.v.into_vector_value(), x, i, "changed")?;
                self.assign(root, TV { ty: object.ty, v: changed.into() }, value_pos, pos)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    // Loops

    /// `for x in array { ... }`, `for i in a..b step s { ... }`
    pub(super) fn for_loop(&mut self, pattern: &Pattern, iter: &Expr, step: Option<&Expr>, body: &Expr, pos: Pos) -> R<TV<'c>> {
        let (head, inside, next, end) = (self.block("for"), self.block("body"), self.block("next"), self.block("end"));
        let counter = self.alloca(self.i64t, "i")?;
        // What the loop variable is on each pass, given the counter.
        enum Over<'c> {
            Range,
            Array(IntValue<'c>, Ty),
            Unknown(Any<'c>),
        }
        let (over, by, limit, inclusive) = match &iter.kind {
            ExprKind::Binary { op: op @ (".." | "..="), left, right } => {
                let from = self.expr(left)?;
                let from = self.coerce(from, Ty::Int, "the start of a range", left.pos)?;
                let to = self.expr(right)?;
                let to = self.coerce(to, Ty::Int, "the end of a range", right.pos)?.into_int_value();
                let by = match step {
                    Some(e) => {
                        let by = self.expr(e)?;
                        let by = self.coerce(by, Ty::Int, "the step of a range", e.pos)?.into_int_value();
                        let moves = self.b.build_int_compare(IntPredicate::NE, by, self.int(0), "moves")?;
                        let stuck = self.split(moves, "ok", "zero_step")?;
                        let ok = self.here();
                        self.at(stuck);
                        self.rt(gfx::rhom_zero_step as *const () as usize, &[self.loc(e.pos)])?;
                        self.ret_error()?;
                        self.at(ok);
                        by
                    }
                    None => self.int(1),
                };
                self.b.build_store(counter, from)?;
                (Over::Range, by, Some(to), *op == "..=")
            }
            _ => {
                if let Some(e) = step {
                    return Err(Diagnostic::new("`step` goes with a range", e.pos).hint("write `for i in 0..n step 2 { ... }`"));
                }
                let whole = self.expr(iter)?;
                self.b.build_store(counter, self.int(0))?;
                match whole.ty {
                    Ty::Array(elem) => (Over::Array(whole.v.into_int_value(), *elem), self.int(1), None, false),
                    Ty::Any | Ty::Or(_) | Ty::Map(_) | Ty::Str => {
                        // A str is gone through as an array of its characters.
                        let [tag, bits] = self.words(self.boxed(whole)?)?;
                        let v = self.check(self.rt(gfx::rhom_for_start as *const () as usize, &[tag, bits, self.loc(iter.pos)])?)?;
                        self.root(any(v))?;
                        let [tag, bits] = self.words(v)?;
                        let length = self.check(self.rt(gfx::rhom_for_length as *const () as usize, &[tag, bits, self.loc(iter.pos)])?)?;
                        (Over::Unknown(v), self.int(1), Some(self.bits(length)?), false)
                    }
                    other => {
                        let hint = if other == Ty::Int { "to count, use a range: `for i in 0..n { ... }`" } else { "use an array, or a range such as `0..n`" };
                        return Err(Diagnostic::new(format!("`for` goes through an array, a str or a range, but this is {}", other.kind().a()), iter.pos).hint(hint));
                    }
                }
            }
        };
        self.b.build_unconditional_branch(head)?;

        self.at(head);
        self.safepoint(pos)?;
        let i = self.b.build_load(self.i64t, counter, "i")?.into_int_value();
        let limit = match (&over, limit) {
            // An array may grow or shrink while the loop runs.
            (Over::Array(array, _), _) => self.b.build_load(self.i64t, self.word(self.to_ptr(*array)?, 1)?, "len")?.into_int_value(),
            (_, limit) => limit.unwrap(),
        };
        let (up, down) = if inclusive { (IntPredicate::SLE, IntPredicate::SGE) } else { (IntPredicate::SLT, IntPredicate::SGT) };
        let rising = self.b.build_int_compare(IntPredicate::SGT, by, self.int(0), "rising")?;
        let more = self.b.build_select(rising, self.b.build_int_compare(up, i, limit, "below")?, self.b.build_int_compare(down, i, limit, "above")?, "more")?;
        self.b.build_conditional_branch(more.into_int_value(), inside, end)?;

        self.at(inside);
        self.frame().scopes.push(HashMap::new());
        let item = match over {
            Over::Range => TV { ty: Ty::Int, v: i.into() },
            Over::Array(array, elem) => {
                let data = self.load_ptr(self.to_ptr(array)?)?;
                let offset = self.b.build_int_mul(i, self.int(elem.stride() as u64), "offset")?;
                let place = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), data, &[offset], "element")? };
                self.load_element(place, elem)?
            }
            Over::Unknown(v) => {
                let [tag, bits] = self.words(v)?;
                any(self.rt(gfx::rhom_for_item as *const () as usize, &[tag, bits, i])?)
            }
        };
        // The array may lose the item while the body still uses it.
        self.root(item)?;
        self.bind(pattern, item, false, false, None, pos)?;
        self.frame().loops.push(Loop { continue_to: next, break_to: end, result: None });
        self.expr(body)?;
        self.frame().loops.pop();
        self.frame().scopes.pop();
        self.b.build_unconditional_branch(next)?;

        self.at(next);
        let i = self.b.build_load(self.i64t, counter, "i")?.into_int_value();
        self.b.build_store(counter, self.b.build_int_add(i, by, "next")?)?;
        self.b.build_unconditional_branch(head)?;

        self.at(end);
        Ok(self.none())
    }
}
