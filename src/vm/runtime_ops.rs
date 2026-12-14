//! JS 可见规范操作的唯一可重入入口（P4 §4.6）。
//!
//! builtin 算法只要可能需要执行用户代码（accessor、`@@toPrimitive`、
//! `valueOf`、`toString`），就必须从这里调用；纯算法继续直接接收 `Heap`。
//! 这里刻意不提供 `Value::to_js_string()` 那类近似转换：它们绕不过用户代码，
//! 会把带自定义 `toString` 的对象静默变成 `"[object Object]"`。

use crate::bytecode::Module;
use crate::vm::property::PropertyKey;
use crate::vm::{RuntimeError, Value, VM};

pub(crate) struct RuntimeOps<'vm, 'm> {
    vm: &'vm mut VM,
    module: &'m Module,
}

impl<'vm, 'm> RuntimeOps<'vm, 'm> {
    pub(crate) fn new(vm: &'vm mut VM, module: &'m Module) -> Self {
        Self { vm, module }
    }

    /// ES 7.1.1 ToPrimitive；`module` 让取方法与调用都能重入当前脚本。
    pub(crate) fn to_primitive(
        &mut self,
        value: &Value,
        hint: &str,
    ) -> Result<Value, RuntimeError> {
        self.vm.to_primitive(value, hint, self.module)
    }

    /// ES 7.1.12 ToString：对象先走可重入的 ToPrimitive("string")，再对
    /// 得到的原语做纯字符串化；Symbol 必须抛 TypeError。
    pub(crate) fn to_string(&mut self, value: &Value) -> Result<String, RuntimeError> {
        let primitive = self.to_primitive(value, "string")?;
        if matches!(primitive, Value::Symbol(_)) {
            return Err(RuntimeError::TypeError(
                "Cannot convert a Symbol value to a string".to_string(),
            ));
        }
        Ok(primitive.to_js_string_primitive())
    }

    /// ES 7.1.12 ToString, keeping lone surrogates intact as WTF-8. Builtins
    /// whose result depends on raw UTF-16 code units (URI encode/decode) must
    /// use this entry instead of the lossy `to_string`.
    pub(crate) fn to_string_wtf8(
        &mut self,
        value: &Value,
    ) -> Result<crate::vm::wtf8::Wtf8Buf, RuntimeError> {
        let primitive = self.to_primitive(value, "string")?;
        crate::vm::convert::to_string_throwing_wtf8(&primitive)
    }

    /// ES 7.1.14 ToPropertyKey：Symbol 直接成为符号键；其余走可重入的
    /// ToPrimitive("string") 再驻留。**禁止**对对象调用 `to_js_string()`：
    /// 那会把带自定义 `toString` 的对象静默变成 `"[object Object]"`。
    pub(crate) fn to_property_key(&mut self, value: &Value) -> Result<PropertyKey, RuntimeError> {
        let primitive = match value {
            Value::Symbol(sym) => return Ok(PropertyKey::Symbol(sym.id)),
            other => self.to_primitive(other, "string")?,
        };
        match primitive {
            Value::Symbol(sym) => Ok(PropertyKey::Symbol(sym.id)),
            other => Ok(PropertyKey::intern(
                &mut self.vm.heap,
                &other.to_js_string_primitive(),
            )),
        }
    }

    /// ES 7.1.3 ToNumber：对象走可重入的 ToPrimitive("number")；
    /// Symbol 必须抛 TypeError，不能静默变成 NaN。
    pub(crate) fn to_number(&mut self, value: &Value) -> Result<f64, RuntimeError> {
        let primitive = self.to_primitive(value, "number")?;
        if matches!(primitive, Value::Symbol(_)) {
            return Err(RuntimeError::TypeError(
                "Cannot convert a Symbol value to a number".to_string(),
            ));
        }
        Ok(primitive.to_number_primitive())
    }
}
