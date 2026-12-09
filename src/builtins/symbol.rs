//! Symbol builtin implementation

use std::rc::Rc;
use std::sync::atomic::Ordering;

use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::{JSObject, NativeFunctionObject};
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::{SymbolData, Value};
pub use crate::vm::symbols::*;

/// Symbol constructor: Symbol(description?)
pub fn symbol_constructor(_heap: &mut Heap, args: &[Value]) -> Result<Value, RuntimeError> {
    // Get optional description argument
    let description = if args.is_empty() {
        None
    } else {
        match &args[0] {
            Value::Undefined => None,
            Value::Null => Some("null".to_string()),
            Value::Bool(b) => Some(b.to_string()),
            Value::Number(n) => Some(format_number(*n)),
            Value::String(s) => Some(s.to_string()),
            Value::Symbol(_) => {
                return Err(RuntimeError::TypeError(
                    "Cannot convert a Symbol value to a string".to_string(),
                ));
            }
            _ => Some("[object Object]".to_string()),
        }
    };

    // Generate unique ID
    let id = SYMBOL_COUNTER.fetch_add(1, Ordering::SeqCst);

    // Create Symbol value
    let symbol_data = SymbolData::new(description, id);
    let symbol = Value::Symbol(Rc::new(symbol_data));
    register_symbol_value(&symbol);
    Ok(symbol)
}
/// Symbol.for(key) - returns a Symbol from the global registry
pub fn symbol_for(args: &[Value]) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        return Err(RuntimeError::TypeError(
            "Symbol.for requires a key argument".to_string(),
        ));
    }

    // Convert argument to string key
    let key = match &args[0] {
        Value::String(s) => s.to_string(),
        Value::Undefined => "undefined".to_string(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => format_number(*n),
        Value::Symbol(_) => {
            return Err(RuntimeError::TypeError(
                "Cannot use Symbol as key for Symbol.for".to_string(),
            ));
        }
        _ => args[0].to_string(),
    };

    // Check global registry first
    with_registry(|registry| {
        {
            let borrowed = registry.borrow();
            if let Some(existing) = borrowed.get(&key) {
                return Ok(existing.clone());
            }
        } // Release borrow

        // Create new symbol and register it
        let id = SYMBOL_COUNTER.fetch_add(1, Ordering::SeqCst);
        // A registered symbol: it may not be used as a weak-collection key.
        let symbol_data = SymbolData::new_registered(Some(key.clone()), id);
        let symbol = Value::Symbol(Rc::new(symbol_data));
        register_symbol_value(&symbol);

        registry.borrow_mut().insert(key, symbol.clone());

        Ok(symbol)
    })
}

/// Symbol.keyFor(sym) - returns the key from the global registry
pub fn symbol_key_for(args: &[Value]) -> Result<Value, RuntimeError> {
    if args.is_empty() {
        return Err(RuntimeError::TypeError(
            "Symbol.keyFor requires a symbol argument".to_string(),
        ));
    }

    match &args[0] {
        Value::Symbol(sym) => {
            with_registry(|registry| {
                let borrowed = registry.borrow();

                // Find the key for this symbol
                for (key, value) in borrowed.iter() {
                    if let Value::Symbol(existing_sym) = value {
                        if existing_sym.id == sym.id {
                            return Ok(Value::String(Rc::new(key.clone())));
                        }
                    }
                }

                // Symbol not found in registry (not created by Symbol.for)
                Ok(Value::Undefined)
            })
        }
        _ => Err(RuntimeError::TypeError(
            "Symbol.keyFor requires a symbol argument".to_string(),
        )),
    }
}

/// Native name of the `Symbol.prototype.description` getter, dispatched by the
/// VM in `call_native_by_name`.
pub const SYMBOL_DESCRIPTION_NATIVE: &str = "__symbol_description__";

/// Register Symbol prototype methods.
///
/// `toString` / `valueOf` are registered as *callable* natives (not as
/// descriptive strings) so that `Symbol.prototype.toString.call(sym)` works;
/// the VM's `call_prototype_method` performs the actual conversion.
pub fn register_symbol_prototype(proto: &Gc<Object>, heap: &mut Heap) {

    super::set_prototype_method_impl(proto, heap, "toString", crate::vm::native::VmSlot::LegacyProto(crate::vm::native::LegacyProtoOp::from_name("toString").expect("legacy proto op")).entry(), 0, "toString");
    super::set_prototype_method_impl(proto, heap, "valueOf", crate::vm::native::VmSlot::SymbolProtoValueOf.entry(), 0, "valueOf");

    // ES 20.4.3.3 `Symbol.prototype[@@toPrimitive]`：先 thisSymbolValue
    //（Symbol wrapper 解包），再原样返回那个 Symbol。
    let to_primitive = Value::Object(heap.alloc(Object::NativeFunction(
        NativeFunctionObject::new("Symbol.toPrimitive", crate::vm::native::NativeEntry::Heap(|_h, this, _args| symbol_to_primitive(this)), 0, "toPrimitive"),
    )));
    if let Value::Object(fn_ref) = &to_primitive {
        for (name, value) in [
            ("name", Value::string("[Symbol.toPrimitive]")),
            ("length", Value::Number(1.0)),
        ] {
            let key = PropertyKey::intern(heap, name);
            let _ = fn_ref.borrow_mut().define_property(
                heap,
                key,
                PropertyDescriptor {
                    value,
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    getter: None,
                    setter: None,
                },
            );
        }
    }
    let _ = proto.borrow_mut().define_property(
        heap,
        crate::builtins::to_primitive_symbol_key(),
        PropertyDescriptor {
            value: to_primitive,
            writable: false,
            enumerable: false,
            configurable: true,
            getter: None,
            setter: None,
        },
    );

    // `Symbol.prototype.description` is an accessor: the getter unwraps the
    // symbol and returns its description (or undefined).
    let getter = Value::Object(heap.alloc(Object::NativeFunction(NativeFunctionObject::new(SYMBOL_DESCRIPTION_NATIVE, crate::vm::native::NativeEntry::VmSpecial(
        crate::vm::native::SpecialOp::SymbolDescription,
    ), 0, "__symbol_description__"))));
    let description_desc = PropertyDescriptor {
        value: Value::Undefined,
        writable: false,
        enumerable: false,
        configurable: true,
        getter: Some(getter),
        setter: None,
    };
    let _ = proto
        .borrow_mut()
        .define_property(heap, PropertyKey::well_known("description").expect("well-known name"), description_desc);

    // `Symbol.prototype[Symbol.toStringTag] === "Symbol"`.
    let tag_desc = PropertyDescriptor {
        value: Value::string("Symbol"),
        writable: false,
        enumerable: false,
        configurable: true,
        getter: None,
        setter: None,
    };
    let _ = proto
        .borrow_mut()
        .define_property(heap, to_string_tag_symbol_key(), tag_desc);
}

/// Register Symbol static methods
pub fn register_symbol_statics(symbol_fn: &Value, symbol_proto: &Gc<Object>, heap: &mut Heap) {
    if let Value::Object(obj) = symbol_fn {
        // `for` / `keyFor` 是纯实现，函数对象自带 `NativeEntry::Heap`。
        use crate::vm::native::{HeapImpl, NativeEntry};
        let pure: &[(&str, usize, HeapImpl)] = &[
            ("for", 1, |_h, _t, a| symbol_for(a)),
            ("keyFor", 1, |_h, _t, a| symbol_key_for(a)),
        ];
        for (name, length, f) in pure {
            super::set_static_method_impl(symbol_fn, name, heap, NativeEntry::Heap(*f), *length, name);
        }

        // Set Symbol.prototype
        obj.borrow_mut().define_property(heap, PropertyKey::well_known("prototype").expect("well-known name"),
            super::constructor_prototype_descriptor(Value::Object(*symbol_proto)),
        );
    }
}

/// Format a number for Symbol description
fn format_number(n: f64) -> String {
    if n.is_nan() {
        "NaN".to_string()
    } else if n.is_infinite() {
        if n.is_sign_positive() {
            "Infinity".to_string()
        } else {
            "-Infinity".to_string()
        }
    } else if n == n.trunc() {
        // Integer
        format!("{:.0}", n)
    } else {
        format!("{}", n)
    }
}

/// Symbol.prototype.toString() implementation
pub fn symbol_to_string(obj: &Value) -> Result<Value, RuntimeError> {
    match obj {
        Value::Symbol(sym) => {
            let desc = match &sym.description {
                Some(d) => format!("Symbol({})", d),
                None => "Symbol()".to_string(),
            };
            Ok(Value::string(&desc))
        }
        _ => Err(RuntimeError::TypeError(
            "Symbol.prototype.toString requires a Symbol".to_string(),
        )),
    }
}

/// Symbol.prototype.valueOf() implementation
pub fn symbol_value_of(obj: &Value) -> Result<Value, RuntimeError> {
    match obj {
        Value::Symbol(_) => Ok(obj.clone()),
        _ => Err(RuntimeError::TypeError(
            "Symbol.prototype.valueOf requires a Symbol".to_string(),
        )),
    }
}

