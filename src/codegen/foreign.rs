//! The call to a C function: the body of the function that an `extern fn` becomes.

use super::*;
use crate::ffi::{self, CSig, CType, Place};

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

    pub(super) fn ccall(&mut self, c: &CCall, pos: Pos) -> R<TV<'c>> {
        let sig = CSig { params: c.params.iter().map(|(_, ty)| ty.clone()).collect(), ret: c.ret.clone() };
        let mut args: Vec<BasicMetadataValueEnum> = Vec::new();
        for (name, ty) in &c.params {
            let local = self.lookup(name).expect("the parameters of an extern fn are its locals");
            let tv = self.read_local(local)?;
            let place = |cstr| self.addr::<Place>(Box::leak(Box::new(Place { function: c.name.clone(), param: name.clone(), cstr })));
            args.push(match ty {
                CType::F32 => self.b.build_float_trunc(tv.v.into_float_value(), self.f32t, "c")?.into(),
                CType::F64 => tv.v.into(),
                CType::Bool => self.b.build_int_z_extend(tv.v.into_int_value(), self.ctx.i32_type(), "c")?.into(),
                CType::CStr => {
                    // The copy that ends in a zero byte is kept, as every result of the runtime is, until this function returns.
                    let copy = self.rt(ffi::rhom_cstr as *const () as usize, &self.words(tv.v.into_struct_value())?)?;
                    let [tag, bits] = self.words(copy)?;
                    let addr = self.check(self.rt(ffi::rhom_address as *const () as usize, &[tag, bits, place(true), self.int(0)])?)?;
                    self.to_ptr(self.bits(addr)?)?.into()
                }
                CType::Ptr => {
                    let [tag, bits] = self.words(tv.v.into_struct_value())?;
                    let addr = self.check(self.rt(ffi::rhom_address as *const () as usize, &[tag, bits, place(false), self.int(0)])?)?;
                    self.to_ptr(self.bits(addr)?)?.into()
                }
                CType::Callback(callback) => {
                    let [tag, bits] = self.words(tv.v.into_struct_value())?;
                    let callback: &'static CSig = Box::leak(callback.clone());
                    let addr = self.check(self.rt(ffi::rhom_callback as *const () as usize, &[tag, bits, self.addr(callback), place(false), self.int(0)])?)?;
                    self.to_ptr(self.bits(addr)?)?.into()
                }
                CType::Void => unreachable!("a parameter is not void"),
                _ => self.c_int(tv.v.into_int_value(), ty)?.into(),
            });
        }
        self.mark(pos)?;
        let function = self.to_ptr(self.int(c.address))?;
        let call = self.b.build_indirect_call(sig.llvm(self.ctx), function, &args, "c")?;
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
            CType::Ptr | CType::Callback(_) => any(self.make(self.int(value::PTR), self.to_int(result().into_pointer_value())?)?),
            ty => TV { ty: Ty::Int, v: self.from_c_int(result().into_int_value(), ty)?.into() },
        })
    }
}
