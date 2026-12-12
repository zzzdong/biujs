pub use crate::vm::convert::{error_constructor};
use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::property::PropertyKey;
use crate::vm::value::Value;

// ─────────────────────────────────────────────────────────
// Error types
// ─────────────────────────────────────────────────────────

pub use crate::vm::convert::ErrorType;



// ─────────────────────────────────────────────────────────
// Error constructors
// ─────────────────────────────────────────────────────────

/// The `cause` descriptor from an options bag, if the bag has an own `cause`.
///
/// The builtin layer cannot run accessors, so only a data property is honoured.


/// `{ writable: true, enumerable: false, configurable: true }` — the attribute
/// set of an error's own `message` (ES 20.5.1.1).




// ─────────────────────────────────────────────────────────
// Error prototype methods
// ─────────────────────────────────────────────────────────

/// `Error.prototype.toString()` (ES 20.5.3.4).
///
/// `name` and `message` are read with `[[Get]]`, i.e. through the prototype
/// chain, and an `undefined` value falls back to `"Error"` / `""`.
pub fn error_prototype_to_string(
    _heap: &mut Heap,
    obj: &Value,
) -> Result<Value, RuntimeError> {
    let Value::Object(obj_ref) = obj else {
        // "If the this value is not an object, throw a TypeError."
        return Err(RuntimeError::TypeError(
            "Error.prototype.toString requires that 'this' be an Object".to_string(),
        ));
    };

    // `name` / `message` 都是常用名：静态表命中，不需要堆（也就不会和 `heap`
    // 的可变借用打架）。
    let get = |prop: &str| -> Option<Value> {
        let key = PropertyKey::well_known(prop)?;
        crate::vm::prototype::find_descriptor(*obj_ref, &key)
            .ok()
            .flatten()
            .map(|(_, desc)| desc.value)
    };

    let name = match get("name") {
        None | Some(Value::Undefined) => "Error".to_string(),
        Some(v) => v.to_js_string_primitive(),
    };
    let message = match get("message") {
        None | Some(Value::Undefined) => String::new(),
        Some(v) => v.to_js_string_primitive(),
    };

    let result = if name.is_empty() {
        message
    } else if message.is_empty() {
        name
    } else {
        format!("{name}: {message}")
    };
    Ok(Value::string(&result))
}

// ─────────────────────────────────────────────────────────
// Setup error prototype methods
// ─────────────────────────────────────────────────────────

/// Setup `Error.prototype`: `name`, `message` and `toString`
/// (ES 20.5.3.1–20.5.3.4; `constructor` is wired up by the caller).
pub fn setup_error_prototype(
    proto: &Gc<Object>,
    _builtins: &crate::builtins::Builtins,
    heap: &mut Heap,
) {
    use crate::vm::property::PropertyDescriptor;

    // `Error.prototype.name` / `.message` are writable, non-enumerable,
    // configurable; `toString` is an ordinary built-in method.
    let writable_string = |value: Value| PropertyDescriptor {
        value,
        writable: true,
        enumerable: false,
        configurable: true,
        getter: None,
        setter: None,
    };
    let _ = proto
        .borrow_mut()
        .define_property(heap, PropertyKey::well_known("name").expect("well-known name"), writable_string(Value::string("Error")));
    let _ = proto
        .borrow_mut()
        .define_property(heap, PropertyKey::well_known("message").expect("well-known name"), writable_string(Value::string("")));

    // Error.prototype.toString
    // 闭包从不被调用（`set_prototype_method` 忽略它）；实现需要 heap，住在
    // `call_prototype_method` 的按名分派里。
    super::set_prototype_method_impl(
        proto,
        heap,
        "toString",
        crate::vm::native::VmSlot::ErrorToString.entry(),
    0, "toString");
}

/// Install the own `name` / `message` properties of a native error prototype.
///
/// `TypeError.prototype.name` is `"TypeError"` and its `message` starts as the
/// empty string (ES 19.5.6.3.2); every other property is inherited from
/// `Error.prototype`.
pub fn setup_native_error_prototype(
    heap: &mut Heap,
    proto: &Gc<Object>,
    name: &str,
) {
    use crate::vm::property::PropertyDescriptor;

    let writable = |value: Value| PropertyDescriptor {
        value,
        writable: true,
        enumerable: false,
        configurable: true,
        getter: None,
        setter: None,
    };
    let _ = proto
        .borrow_mut()
        .define_property(heap, PropertyKey::well_known("name").expect("well-known name"), writable(Value::string(name)));
    let _ = proto
        .borrow_mut()
        .define_property(heap, PropertyKey::well_known("message").expect("well-known name"), writable(Value::string("")));
}
