//! Iterator / Generator intrinsic prototypes (ES2015 25.1 / 25.2 / 25.3).
//!
//! Iterator and generator instances carry no own methods: `next` / `return` /
//! `throw` / `[Symbol.iterator]` live on these per-realm shared prototypes,
//! which also brand-check their receiver.

use crate::RuntimeError;
use crate::vm::convert::method_descriptor;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::iterator::{
    IteratorPrototypeKind, iterator_symbol_key,
};
use crate::vm::native::{NativeEntry, NativeState, SpecialOp};
use crate::vm::object::NativeFunctionObject;
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::symbols::to_string_tag_symbol_key;
use crate::vm::value::Value;

fn native_value(
    heap: &mut Heap,
    name: &str,
    entry: NativeEntry,
    length: usize,
    display: &str,
) -> Value {
    Value::Object(heap.alloc(Object::NativeFunction(NativeFunctionObject::new(
        name,
        entry,
        length,
        display.to_string(),
    ))))
}

fn define(heap: &mut Heap, object: &Gc<Object>, key: PropertyKey, desc: PropertyDescriptor) {
    let _ = object.borrow_mut().define_property(heap, key, desc);
}

fn data(value: Value, writable: bool, configurable: bool) -> PropertyDescriptor {
    PropertyDescriptor {
        value,
        writable,
        enumerable: false,
        configurable,
        getter: None,
        setter: None,
    }
}

fn generator_function_constructor(
    _heap: &mut Heap,
    _this: &Value,
    _args: &[Value],
) -> Result<Value, RuntimeError> {
    Err(RuntimeError::TypeError(
        "GeneratorFunction constructor is not supported (eval-like features are disabled)"
            .to_string(),
    ))
}

pub(crate) struct IteratorPrototypes<'a> {
    pub iterator: &'a Gc<Object>,
    pub array: &'a Gc<Object>,
    pub string: &'a Gc<Object>,
    pub map: &'a Gc<Object>,
    pub set: &'a Gc<Object>,
    pub generator_function: &'a Gc<Object>,
    pub generator: &'a Gc<Object>,
}

pub(crate) fn register_iterator_prototypes(heap: &mut Heap, p: IteratorPrototypes<'_>) {
    // %IteratorPrototype%[Symbol.iterator] returns the receiver itself.
    let identity = native_value(
        heap,
        "[Symbol.iterator]",
        NativeEntry::VmSpecial(SpecialOp::IteratorIdentity),
        0,
        "[Symbol.iterator]",
    );
    define(
        heap,
        p.iterator,
        iterator_symbol_key(),
        method_descriptor(identity),
    );

    for (proto, kind, tag) in [
        (p.array, IteratorPrototypeKind::Array, "Array Iterator"),
        (p.string, IteratorPrototypeKind::String, "String Iterator"),
        (p.map, IteratorPrototypeKind::Map, "Map Iterator"),
        (p.set, IteratorPrototypeKind::Set, "Set Iterator"),
    ] {
        let next = native_value(
            heap,
            "next",
            NativeEntry::State(NativeState::IteratorPrototypeNext(kind)),
            0,
            "next",
        );
        define(
            heap,
            proto,
            PropertyKey::well_known("next").expect("well-known name"),
            method_descriptor(next),
        );
        define(
            heap,
            proto,
            to_string_tag_symbol_key(),
            data(Value::string(tag), false, true),
        );
    }

    // %GeneratorFunction% constructor: exposed only through
    // Object.getPrototypeOf(function*(){}).constructor.
    let generator_ctor = native_value(
        heap,
        "GeneratorFunction",
        NativeEntry::Heap(generator_function_constructor),
        1,
        "GeneratorFunction",
    );
    let generator_ctor_gc = match &generator_ctor {
        Value::Object(obj) => *obj,
        _ => unreachable!("native_value returns an object"),
    };
    define(
        heap,
        &generator_ctor_gc,
        PropertyKey::well_known("prototype").expect("well-known name"),
        data(Value::Object(*p.generator_function), false, false),
    );
    define(
        heap,
        p.generator_function,
        PropertyKey::well_known("constructor").expect("well-known name"),
        data(generator_ctor.clone(), false, true),
    );
    define(
        heap,
        p.generator_function,
        PropertyKey::well_known("prototype").expect("well-known name"),
        data(Value::Object(*p.generator), false, true),
    );
    define(
        heap,
        p.generator_function,
        to_string_tag_symbol_key(),
        data(Value::string("GeneratorFunction"), false, true),
    );

    // %Generator% (the prototype of every generator instance).
    define(
        heap,
        p.generator,
        PropertyKey::well_known("constructor").expect("well-known name"),
        data(Value::Object(*p.generator_function), false, true),
    );
    for (name, state) in [
        ("next", NativeState::GeneratorPrototypeNext),
        ("return", NativeState::GeneratorPrototypeReturn),
        ("throw", NativeState::GeneratorPrototypeThrow),
    ] {
        let method = native_value(
            heap,
            name,
            NativeEntry::State(state),
            1,
            name,
        );
        define(
            heap,
            p.generator,
            PropertyKey::well_known(name).expect("well-known name"),
            method_descriptor(method),
        );
    }
    define(
        heap,
        p.generator,
        to_string_tag_symbol_key(),
        data(Value::string("Generator"), false, true),
    );
}
