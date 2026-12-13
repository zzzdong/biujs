//! Symbol 身份、well-known key 与值注册表（下移到 vm 层以解除模块环）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::RuntimeError;
use crate::vm::property::PropertyKey;
use crate::vm::gc::Heap;
use crate::vm::value::{SymbolData, Value};

// Global counter for unique Symbol IDs
pub(crate) static SYMBOL_COUNTER: AtomicU64 = AtomicU64::new(1);

// Global Symbol registry: key -> Symbol
// TODO: Move this into VM state for better encapsulation
thread_local! {
    pub(crate) static SYMBOL_REGISTRY: RefCell<HashMap<String, Value>> = RefCell::new(HashMap::new());
}

// ─────────────────────────────────────────────────────────
// Well-known symbols (ES 19.4.2.1)
// ─────────────────────────────────────────────────────────

/// Ids of the well-known symbols. They live just below `u64::MAX` so they can
/// never collide with the runtime counter (`SYMBOL_COUNTER` starts at 1), and
/// every subsystem can name the symbol it needs instead of repeating a literal.
///
/// `Symbol.iterator` is defined in `vm::iterator` (the iteration protocol was
/// the first consumer); the rest live here, next to the Symbol builtin.
pub const HAS_INSTANCE_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_0002;
pub const IS_CONCAT_SPREADABLE_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_0003;
pub const TO_PRIMITIVE_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_0004;
pub const TO_STRING_TAG_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_0005;
pub const SPECIES_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_0006;
/// `Symbol.unscopables`（Array.prototype 上的 @@unscopables）。
pub const UNSCOPABLES_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_0007;
/// `Symbol.match` / `Symbol.replace` / `Symbol.search` / `Symbol.split`
/// (`0x…0009` 是 `Symbol.matchAll`，定义在 `regexp.rs`)。
///
/// The four are the protocol `String.prototype.{match,replace,search,split}`
/// dispatch through (ES 21.1.3.x step 2): a user object may carry them to take
/// over the operation, and `RegExp.prototype` carries the built-in versions.
pub const MATCH_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_0008;
pub const REPLACE_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_000A;
pub const SEARCH_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_000B;
pub const SPLIT_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_000C;

/// `Symbol.match` 等四个协议符号作为属性键。
pub fn match_symbol_key() -> PropertyKey {
    PropertyKey::Symbol(MATCH_SYMBOL_ID)
}

pub fn replace_symbol_key() -> PropertyKey {
    PropertyKey::Symbol(REPLACE_SYMBOL_ID)
}

pub fn search_symbol_key() -> PropertyKey {
    PropertyKey::Symbol(SEARCH_SYMBOL_ID)
}

pub fn split_symbol_key() -> PropertyKey {
    PropertyKey::Symbol(SPLIT_SYMBOL_ID)
}

/// `Symbol.toPrimitive` as a property key.
pub fn to_primitive_symbol_key() -> PropertyKey {
    PropertyKey::Symbol(TO_PRIMITIVE_SYMBOL_ID)
}

/// `Symbol.toStringTag` as a property key.
pub fn to_string_tag_symbol_key() -> PropertyKey {
    PropertyKey::Symbol(TO_STRING_TAG_SYMBOL_ID)
}

/// `Symbol.isConcatSpreadable` as a property key.
pub fn is_concat_spreadable_symbol_key() -> PropertyKey {
    PropertyKey::Symbol(IS_CONCAT_SPREADABLE_SYMBOL_ID)
}

/// `Symbol.hasInstance` as a property key.
pub fn has_instance_symbol_key() -> PropertyKey {
    PropertyKey::Symbol(HAS_INSTANCE_SYMBOL_ID)
}

/// `Symbol.species` as a property key (ES 19.4.2.13).
pub fn unscopables_symbol_key() -> PropertyKey {
    PropertyKey::Symbol(UNSCOPABLES_SYMBOL_ID)
}

pub fn species_symbol_key() -> PropertyKey {
    PropertyKey::Symbol(SPECIES_SYMBOL_ID)
}

// ─────────────────────────────────────────────────────────
// Symbol value registry
// ─────────────────────────────────────────────────────────

thread_local! {
    /// Every symbol value ever created, keyed by id.
    ///
    /// A `PropertyKey::Symbol` only carries the id, so recovering the *value*
    /// (with its description) for `Object.getOwnPropertySymbols` and symbol
    /// property iteration needs this lookup.
    pub(crate) static SYMBOL_VALUES: RefCell<HashMap<u64, Value>> = RefCell::new(HashMap::new());
}

/// Remember a freshly created symbol so [`symbol_value_by_id`] can find it.
pub fn register_symbol_value(value: &Value) {
    if let Value::Symbol(sym) = value {
        SYMBOL_VALUES.with(|values| {
            values.borrow_mut().insert(sym.id, value.clone());
        });
    }
}

/// The symbol value with `id`, falling back to a description-less symbol when
/// the value predates the registry.
pub fn symbol_value_by_id(id: u64) -> Value {
    SYMBOL_VALUES
        .with(|values| values.borrow().get(&id).cloned())
        .unwrap_or_else(|| Value::Symbol(Rc::new(SymbolData::new(None, id))))
}

/// Get reference to the global symbol registry
pub(crate) fn with_registry<F, R>(f: F) -> R
where
    F: FnOnce(&RefCell<HashMap<String, Value>>) -> R,
{
    SYMBOL_REGISTRY.with(f)
}


/// `Symbol.prototype[@@toPrimitive]`：thisSymbolValue 后原样返回 Symbol。
pub fn symbol_to_primitive(obj: &Value) -> Result<Value, RuntimeError> {
    // thisSymbolValue：直接读包装对象的 [[SymbolData]]。不能走 ToPrimitive，
    // 否则会再次调用 @@toPrimitive 自己而无限递归。
    let value = match obj {
        Value::Object(obj_ref) => match &*obj_ref.borrow() {
            crate::vm::gc::Object::PrimitiveWrapper(wrapper) => wrapper.primitive(),
            _ => Value::Undefined,
        },
        other => other.clone(),
    };
    match value {
        Value::Symbol(_) => Ok(value),
        _ => Err(RuntimeError::TypeError(
            "Symbol.prototype[Symbol.toPrimitive] requires a Symbol".to_string(),
        )),
    }
}

/// Symbol.prototype.description getter
pub fn symbol_description(obj: &Value) -> Result<Value, RuntimeError> {
    // A Symbol wrapper (`Object(sym)`) unwraps to its [[SymbolData]] first.
    if let Value::Object(obj_ref) = obj {
        let kind = obj_ref.borrow().kind();
        if kind == crate::vm::property::ObjectKind::Symbol {
            let prim = obj.to_primitive("default");
            return symbol_description(&prim);
        }
    }
    match obj {
        Value::Symbol(sym) => match &sym.description {
            Some(desc) => Ok(Value::string(desc)),
            None => Ok(Value::Undefined),
        },
        _ => Err(RuntimeError::TypeError(
            "Symbol.prototype.description requires a Symbol".to_string(),
        )),
    }
}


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
            Value::Number(n) => Some(crate::vm::convert::format_number(*n)),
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
