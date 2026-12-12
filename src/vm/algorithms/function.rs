//! Function.prototype.toString 的纯文本生成。

use crate::RuntimeError;
use crate::vm::ObjectKind;
use crate::vm::property::PropertyKey;
use crate::vm::value::Value;

/// `Function.prototype.toString()` (ES 19.2.3.5).
///
/// 引擎不保留源码文本，所以答案取规范允许的**实现自定义**形式：
/// `function name(...) { [native code] }`。test262 的
/// `assertToStringOrNativeFunction` 明确接受这种形式；要点是它必须是**函数语法**
/// 且带上函数自己的 `name`，而不是 `Object.prototype.toString` 的
/// `"[object Function]"`。
///
/// `name` 只有在能原样写成 `IdentifierName`（访问器是 `get `/`set ` + 名字）
/// 时才内联，否则省略名字 —— 例如 bound function 的 `"bound f"` 是合法 `name`
/// 但不是合法标识符，直接拼接会产出非函数语法的字符串。
pub fn function_prototype_to_string(obj: &Value) -> Result<Value, RuntimeError> {
    let Value::Object(obj_ref) = obj else {
        return Err(RuntimeError::TypeError(
            "Function.prototype.toString called on non-function".to_string(),
        ));
    };
    let name = {
        let borrowed = obj_ref.borrow();
        if !matches!(
            borrowed.kind(),
            ObjectKind::Function | ObjectKind::NativeFunction | ObjectKind::Proxy
        ) || !obj.is_callable()
        {
            return Err(RuntimeError::TypeError(
                "Function.prototype.toString called on non-function".to_string(),
            ));
        }
        borrowed
            .property_get(&PropertyKey::well_known("name").expect("well-known name"))
            .map(|desc| desc.value.to_js_string_primitive())
            .unwrap_or_default()
    };
    Ok(Value::string(&format!(
        "function {}() {{ [native code] }}",
        function_source_name(&name)
    )))
}

/// `name` → 可以紧跟在 `function ` 后面的文本（含访问器前缀）。
fn function_source_name(name: &str) -> &str {
    for prefix in ["get ", "set "] {
        if let Some(rest) = name.strip_prefix(prefix) {
            if is_identifier_name(rest) {
                return name;
            }
        }
    }
    if is_identifier_name(name) {
        name
    } else {
        ""
    }
}

/// 够用的 `IdentifierName` 判定：首字符是字母/`_`/`$`，其余是字母数字/`_`/`$`。
fn is_identifier_name(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first.is_alphabetic() || first == '_' || first == '$' => {}
        _ => return false,
    }
    chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}
