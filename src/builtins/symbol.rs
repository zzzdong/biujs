//! Symbol builtin implementation

use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::NativeFunctionObject;
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;
pub use crate::vm::symbols::*;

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
                            return Ok(Value::string(key.as_str()));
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

    super::set_prototype_method_impl(proto, heap, "toString", crate::vm::native::NativeEntry::Vm(crate::builtins::dispatch::symbol_to_string), 0, "toString");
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
        // `for` 的 ToString(key) 可重入脚本，走 VM 槽位；`keyFor` 仍是纯实现。
        use crate::vm::native::{HeapImpl, NativeEntry, VmSlot};
        super::set_static_method_impl(symbol_fn, "for", heap, VmSlot::SymbolFor.entry(), 1, "for");
        let key_for: HeapImpl = |_h, _t, a| symbol_key_for(a);
        super::set_static_method_impl(symbol_fn, "keyFor", heap, NativeEntry::Heap(key_for), 1, "keyFor");

        // Set Symbol.prototype
        obj.borrow_mut().define_property(heap, PropertyKey::well_known("prototype").expect("well-known name"),
            super::constructor_prototype_descriptor(Value::Object(*symbol_proto)),
        );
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

