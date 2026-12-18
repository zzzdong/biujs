//! `RegExp` (ES 22.2) registration.
//!
//! The algorithms live in the VM (`vm::exotic::regexp::protocol`) because
//! `exec`, the four `@@` protocols, species constructors and replacement
//! callbacks may all execute user code.  This module only installs the
//! function objects and their observable metadata.

pub use crate::vm::exotic::regexp::match_all_matches;
pub use crate::vm::exotic::regexp::is_regexp_receiver;

use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::native::{NativeEntry, RegExpOp};
use crate::vm::object::NativeFunctionObject;
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;

/// `RegExp.prototype[Symbol.matchAll]` — the id the well-known symbol table
/// registers for it.  `matchAll` is later than the ES2015 target, but the
/// intrinsic is harmless and keeps the realm's symbol surface coherent.
const MATCH_ALL_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_0009;

/// Internal identity of `get RegExp[Symbol.species]`.
pub const REGEXP_SPECIES_NATIVE: &str = "regexp.species";

pub fn register_regexp_prototype(proto: &Gc<Object>, heap: &mut Heap) {
    for (name, op, length) in [
        ("exec", RegExpOp::Exec, 1),
        ("test", RegExpOp::Test, 1),
        ("toString", RegExpOp::ToString, 0),
    ] {
        super::set_prototype_method_impl(
            proto,
            heap,
            name,
            NativeEntry::VmRegExp(op),
            length,
            name,
        );
    }

    // `RegExp.prototype[Symbol.matchAll]` is handled by the VM because the
    // result is an iterator.  It must be installed under the symbol key.
    let match_all = super::method_descriptor(Value::Object(heap.alloc(Object::NativeFunction(
        NativeFunctionObject::new(
            "regexp.matchAll",
            crate::vm::native::VmSlot::MatchAll.entry(),
            1,
            "matchAll",
        ),
    ))));
    let _ = proto
        .borrow_mut()
        .define_property(heap, PropertyKey::Symbol(MATCH_ALL_SYMBOL_ID), match_all);

    // The four ES2015 symbol protocols.  Their names and lengths are
    // observable, so they are fixed at registration time.
    for (key, op, length, display) in [
        (
            super::match_symbol_key(),
            RegExpOp::Match,
            1,
            "[Symbol.match]",
        ),
        (
            super::replace_symbol_key(),
            RegExpOp::Replace,
            2,
            "[Symbol.replace]",
        ),
        (
            super::search_symbol_key(),
            RegExpOp::Search,
            1,
            "[Symbol.search]",
        ),
        (
            super::split_symbol_key(),
            RegExpOp::Split,
            2,
            "[Symbol.split]",
        ),
    ] {
        let desc = super::method_descriptor(Value::Object(
            heap.alloc(Object::NativeFunction(NativeFunctionObject::new(
                "regexp.protocol",
                NativeEntry::VmRegExp(op),
                length,
                display,
            ))),
        ));
        let _ = proto.borrow_mut().define_property(heap, key, desc);
    }

    // `source`, `flags` and the six boolean flag reads are accessors on
    // `RegExp.prototype`.  The instance itself owns only `lastIndex`.
    for (name, op) in [
        ("source", RegExpOp::GetSource),
        ("flags", RegExpOp::GetFlags),
        ("global", RegExpOp::GetGlobal),
        ("ignoreCase", RegExpOp::GetIgnoreCase),
        ("multiline", RegExpOp::GetMultiline),
        ("sticky", RegExpOp::GetSticky),
        ("unicode", RegExpOp::GetUnicode),
        ("dotAll", RegExpOp::GetDotAll),
    ] {
        let getter = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new(
                "regexp.getter",
                NativeEntry::VmRegExp(op),
                0,
                format!("get {name}"),
            ),
        )));
        let desc = PropertyDescriptor {
            value: Value::Undefined,
            writable: false,
            enumerable: false,
            configurable: true,
            getter: Some(getter),
            setter: None,
        };
        let key = PropertyKey::intern(heap, name);
        let _ = proto.borrow_mut().define_property(heap, key, desc);
    }
}
