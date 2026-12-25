//! The call to a C function: the body of the function that an `extern fn` becomes.

use super::*;
use crate::cstruct::{self, Pass};
use crate::ffi::{self, CSig, Place};

impl<'c, 'g> Codegen<'c, 'g> {
    /// An int of the function's own type, as C takes it: cut to the C type's
    /// width, then extended to the 32 or 64 bits it travels in.
    fn c_int(&self, v: IntValue<'c>, ty: &CType) -> R<IntValue<'c>> {
        let (bits, signed) = ty.int().unwrap();
        if bits == 64 {
            return Ok(v);
        }
        let i32t = self.ctx.i32_type();
        if bits == 32 {
            return Ok(self.b.build_int_truncate(v, i32t, "c")?);
        }
        let narrow = self.b.build_int_truncate(v, self.ctx.custom_width_int_type(std::num::NonZeroU32::new(bits).unwrap()).map_err(|e| Diagnostic::new(e.to_string(), Pos::default()))?, "narrow")?;
        Ok(if signed { self.b.build_int_s_extend(narrow, i32t, "c")? } else { self.b.build_int_z_extend(narrow, i32t, "c")? })
    }

    /// An int that C returned, as an `int`: only the C type's own bits are trusted.
    fn from_c_int(&self, v: IntValue<'c>, ty: &CType) -> R<IntValue<'c>> {
        let (bits, signed) = ty.int().unwrap();
        if bits == 64 {
            return Ok(v);
        }
        let narrow = self.b.build_int_truncate_or_bit_cast(v, self.ctx.custom_width_int_type(std::num::NonZeroU32::new(bits).unwrap()).map_err(|e| Diagnostic::new(e.to_string(), Pos::default()))?, "narrow")?;
        Ok(if signed { self.b.build_int_s_extend(narrow, self.i64t, "int")? } else { self.b.build_int_z_extend(narrow, self.i64t, "int")? })
    }

    /// A place in a struct's bytes.
    fn within(&self, base: PointerValue<'c>, offset: usize) -> R<PointerValue<'c>> {
        Ok(unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), base, &[self.int(offset as u64)], "at")? })
    }

    /// Room for a struct while it is read or written piece by piece.
    fn room(&self, def: &'static StructDef) -> R<PointerValue<'c>> {
        let words = cstruct::padded(cstruct::layout(def).expect("a struct in a C signature has a layout")) as u64 / 8;
        Ok(self.b.build_array_alloca(self.i64t, self.int(words), "struct")?)
    }

    pub(super) fn ccall(&mut self, c: &CCall, pos: Pos) -> R<TV<'c>> {
        if self.capture.is_some_and(|capture| capture.target == crate::aot::For::Wasm) {
            return Err(Diagnostic::new(format!("`{}` is a C function, and a program built for wasm cannot call C yet", c.name), pos)
                .hint("`rhom build --native` builds a program for this machine, which can; so can running it with `rhom`"));
        }
        let sig = CSig { params: c.params.iter().map(|(_, ty)| ty.clone()).collect(), ret: c.ret.clone() };
        let low = sig.lower(self.ctx);
        let mut args: Vec<BasicMetadataValueEnum> = Vec::new();
        // A struct result that comes back in memory is written where a hidden first argument points.
        let result_at = match (&c.ret, &low.ret) {
            (CType::Struct(def), Some(pass)) => {
                let room = self.room(def.0)?;
                if *pass == Pass::Memory {
                    args.push(room.into());
                }
                Some(room)
            }
            _ => None,
        };
        for ((name, ty), pass) in c.params.iter().zip(&low.params) {
            let local = self.lookup(name).expect("the parameters of an extern fn are its locals");
            let tv = self.read_local(local)?;
            let place = |cstr, def: Option<ffi::Def>, by_value| self.addr::<Place>(Box::leak(Box::new(Place { function: c.name.clone(), param: name.clone(), cstr, def, by_value })));
            // A struct, or an array of structs, is packed as C lays it out; the
            // bytes are kept, as every result of the runtime is, until this function returns.
            let address = |cg: &Self, def: Option<ffi::Def>, by_value: bool| -> R<PointerValue<'c>> {
                let [tag, bits] = cg.words(cg.boxed(tv)?)?;
                let packed = cg.check(cg.rt(cstruct::rhom_pack as *const () as usize, &[tag, bits, place(false, def, by_value), cg.int(0)])?)?;
                let [tag, bits] = cg.words(packed)?;
                let addr = cg.check(cg.rt(ffi::rhom_address as *const () as usize, &[tag, bits, place(false, def, by_value), cg.int(0)])?)?;
                cg.to_ptr(cg.bits(addr)?)
            };
            match ty {
                CType::F32 => args.push(self.b.build_float_trunc(tv.v.into_float_value(), self.f32t, "c")?.into()),
                CType::F64 => args.push(tv.v.into()),
                CType::Bool => args.push(self.b.build_int_z_extend(tv.v.into_int_value(), self.ctx.i32_type(), "c")?.into()),
                CType::CStr => {
                    // The copy that ends in a zero byte is kept in the same way.
                    let copy = self.rt(ffi::rhom_cstr as *const () as usize, &self.words(tv.v.into_struct_value())?)?;
                    let [tag, bits] = self.words(copy)?;
                    let addr = self.check(self.rt(ffi::rhom_address as *const () as usize, &[tag, bits, place(true, None, false), self.int(0)])?)?;
                    args.push(self.to_ptr(self.bits(addr)?)?.into());
                }
                CType::Ptr(pointee) => args.push(address(self, *pointee, false)?.into()),
                CType::Struct(def) => {
                    let from = address(self, Some(*def), true)?;
                    match pass.as_ref().expect("a struct parameter has a way to be passed") {
                        Pass::Memory => args.push(from.into()),
                        Pass::Parts { pieces, array: true } => args.push(self.b.build_load(ffi::pieces_type(self.ctx, pieces, true), from, "struct")?.into()),
                        Pass::Parts { pieces, array: false } => {
                            for (piece, offset) in pieces {
                                args.push(self.b.build_load(piece.llvm(self.ctx), self.within(from, *offset)?, "part")?.into());
                            }
                        }
                    }
                }
                CType::Callback(callback) => {
                    let [tag, bits] = self.words(tv.v.into_struct_value())?;
                    let callback: &'static CSig = Box::leak(callback.clone());
                    let addr = self.check(self.rt(ffi::rhom_callback as *const () as usize, &[tag, bits, self.addr(callback), place(false, None, false), self.int(0)])?)?;
                    args.push(self.to_ptr(self.bits(addr)?)?.into());
                }
                CType::Void | CType::Floats(_) => unreachable!("not the type of a parameter"),
                _ => args.push(self.c_int(tv.v.into_int_value(), ty)?.into()),
            }
        }
        self.mark(pos)?;
        // A built program finds the function when it starts, and keeps its address in the table.
        let function = self.to_ptr(match self.capture {
            Some(capture) => self.entry(capture.c_function(c.address)),
            None => self.int(c.address),
        })?;
        let call = self.b.build_indirect_call(low.ty, function, &args, "c")?;
        low.mark_call(self.ctx, call);
        let result = || call.try_as_basic_value().unwrap_basic();
        Ok(match &c.ret {
            CType::Void => self.none(),
            CType::F32 => TV { ty: Ty::Float, v: self.b.build_float_ext(result().into_float_value(), self.f64t, "float")?.into() },
            CType::F64 => TV { ty: Ty::Float, v: result() },
            CType::Bool => {
                let byte = self.b.build_int_truncate(result().into_int_value(), self.ctx.i8_type(), "byte")?;
                TV { ty: Ty::Bool, v: self.b.build_int_compare(IntPredicate::NE, byte, self.ctx.i8_type().const_zero(), "bool")?.into() }
            }
            CType::CStr => {
                let addr = self.to_int(result().into_pointer_value())?;
                any(self.rt(ffi::rhom_from_cstr as *const () as usize, &[addr])?)
            }
            CType::Ptr(_) | CType::Callback(_) => any(self.make(self.int(value::PTR), self.to_int(result().into_pointer_value())?)?),
            CType::Struct(def) => {
                let room = result_at.unwrap();
                match low.ret.as_ref().unwrap() {
                    Pass::Memory => {}
                    Pass::Parts { pieces, array } if *array || pieces.len() == 1 => {
                        self.b.build_store(room, result())?;
                    }
                    Pass::Parts { pieces, .. } => {
                        for (i, (_, offset)) in pieces.iter().enumerate() {
                            let part = self.b.build_extract_value(result().into_struct_value(), i as u32, "part")?;
                            self.b.build_store(self.within(room, *offset)?, part)?;
                        }
                    }
                }
                any(self.rt(cstruct::rhom_unpack as *const () as usize, &[self.to_int(room)?, self.addr(def.0)])?)
            }
            CType::Floats(_) => unreachable!("not the type of a result"),
            ty => TV { ty: Ty::Int, v: self.from_c_int(result().into_int_value(), ty)?.into() },
        })
    }
}
