mod array;
mod dispatch;
mod boolean;
pub(crate) mod date;
mod promise;
mod regexp;
mod error;
mod function;
mod iterator;
mod json;
mod map;
mod math;
mod number;
pub(crate) mod object;
mod set;
mod string;
mod weak;
mod symbol;

use std::collections::HashMap;
use std::rc::Rc;

use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::JSObject;
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;
use crate::vm::native::{GlobalBuiltin, NativeConstruct, NativeEntry};

pub use crate::vm::ObjectKind;
pub use crate::vm::algorithms::{CLASS_CTOR_FLAG, MAX_MATERIALIZED_LEN};
pub use crate::vm::convert::{is_unknown_builtin, number_to_string, number_to_string_radix};
pub use crate::vm::convert::{
    wrapper_prototype, to_object, to_integer_or_infinity, to_uint16, to_uint32_number, next_char_boundary, require_object_coercible, to_string_throwing, to_number_throwing, string_receiver, string_receiver_wtf8, require_string, to_integer_or_infinity_throwing, to_length_throwing, method_descriptor, require_number, is_native_function, native_function_name,
};


pub use array::{
    ARRAY_SPECIES_NATIVE, array_constructor, validate_array_length,
};
pub use date::{date_as_function, date_construct_value};
pub use regexp::match_all_matches;
pub use regexp::{
    REGEXP_GETTER_PREFIX, REGEXP_SPECIES_NATIVE, is_regexp_receiver, regexp_match,
    regexp_prototype_getter, regexp_replace, regexp_search, regexp_split,
};
pub mod typedarray;
pub mod reflect;
pub mod proxy;
pub use regexp::regexp_construct_value;
pub use boolean::boolean_constructor;
pub use error::{
    ErrorType, error_constructor, setup_error_prototype, setup_native_error_prototype,
};
pub use function::{
    FUNCTION_PROTO_TO_STRING_NATIVE, FUNCTION_THROW_TYPE_ERROR_NATIVE, function_constructor,
    function_prototype_to_string, setup_function_prototype,
};
pub use json::{
    json_number, json_parse, json_stringify, own_enumerable_string_keys, quote_json_string,
    register_json,
};
pub use map::{
    MAP_SIZE_NATIVE, MAP_SPECIES_NATIVE, map_clear, map_delete, map_get, map_has, map_set,
    map_size, register_map_prototype,
};
pub use number::{
    number_constructor, number_is_finite, number_is_integer, number_is_nan, number_to_exponential,
    number_to_exponential_ready, number_to_fixed, number_to_fixed_ready, number_to_precision,
    number_to_precision_ready,
};
pub use object::{
    OBJECT_PROTO_GET_NATIVE, OBJECT_PROTO_SET_NATIVE, OBJECT_TO_STRING_NATIVE,
    object_constructor, object_proto_getter, object_proto_setter, object_prototype_to_string,
};
pub use promise::PROMISE_SPECIES_NATIVE;
pub use set::{
    SET_SIZE_NATIVE, SET_SPECIES_NATIVE, register_set_prototype, set_add, set_clear, set_delete,
    set_has, set_size,
};
pub use weak::{
    can_be_held_weakly, register_weakmap_prototype, register_weakset_prototype, weakmap_delete,
    weakmap_get, weakmap_has, weakmap_set, weakset_add, weakset_delete, weakset_has,
};

// ─────────────────────────────────────────────────────────
// Wrapper-object prototypes (for `Object(value)` / ToObject)
// ─────────────────────────────────────────────────────────

/// `Function.prototype` 自身的分派名。
///
/// ES 19.2.3：`Function.prototype` **本身是一个函数对象** —— `typeof` 是
/// "function"、调用它返回 undefined、`length` 是 0、`name` 是空字符串。
/// 这决定了两件可观察的事：`Object.prototype.toString.call(Function.prototype)`
/// 是 "[object Function]"，以及 `[] instanceof Function.prototype` 能走
/// OrdinaryHasInstance（RHS 可调用）—— 以前它是普通对象，那类用例一律
/// "Right-hand side of 'instanceof' is not callable"。
pub const FUNCTION_PROTO_NATIVE: &str = "__function_proto__";

/// `Function.prototype[Symbol.hasInstance]` 的分派名（ES 20.2.3.6）。
///
/// 它**不是** `instanceof` 的通用路径：规范要求它直接调
/// `OrdinaryHasInstance(this, V)`（不带 `@@hasInstance` 再分派，否则自递归），
/// `this` 不可调用时返回 false 而不是抛错。
pub const FUNCTION_HAS_INSTANCE_NATIVE: &str = "__function_has_instance__";

/// Make `proto` the prototype of wrappers created by `to_object` for the
/// constructor `name` (`"Number"`, `"String"`, `"Boolean"`, `"Symbol"`,
/// `"Object"`). The table lives in the heap's realm, never in TLS.
pub fn register_wrapper_prototype(heap: &mut Heap, name: &'static str, proto: Gc<Object>) {
    heap.realm_mut().register(name, proto);
}

/// Look up a built-in prototype in `heap`'s realm. Constructors take `&Heap`
/// explicitly so two live VMs cannot hand each other a `Gc` from the wrong heap.


/// ES `ToObject` (7.1.13): primitives are boxed in a wrapper object whose
/// prototype is the corresponding built-in prototype; objects pass through;
/// `undefined`/`null` raise `TypeError`.


/// ES `ToIntegerOrInfinity` (7.1.5), saturating `±Infinity` to `i64` bounds.


/// ES `ToUint16` (7.1.6): `ToNumber` first, then the value modulo 2**16.


// ─────────────────────────────────────────────────────────
// Abstract operations with their abrupt completions
// ─────────────────────────────────────────────────────────
//
// `Value::to_number` / `Value::to_js_string` are the *total* implementations:
// they always produce something, because the places that use them (array `join`,
// `format!`-style diagnostics, the `ToString` opcode) have no `Result` channel.
// A built-in defined by the spec with `? ToNumber(x)` / `? ToString(x)` cannot
// use those: `ToNumber(Symbol)` and `ToString(Symbol)` are TypeErrors, and
// silently turning them into `NaN` / `"Symbol()"` is what made whole families of
// `return-abrupt-*` tests fail. The helpers below are the throwing counterparts.

/// ES `RequireObjectCoercible` (7.2.1).
///
/// `undefined` and `null` have no object form, so every built-in that starts
/// with `Let O be ? ToObject(this)` — or needs the *receiver itself* rather than
/// a wrapper — reports a TypeError here.
/// ES `ToUint32` on an **already converted** number: NaN / ±∞ / 0 → 0, then
/// `trunc(n) modulo 2**32`.
///
/// `-1` is `4294967295`, not 0 — that is what makes
/// `"a,b".split(",", -1)` keep both pieces while `"a,b".split(",", 0)` returns
/// an empty array.


/// Next byte offset after `at` that sits on a `char` boundary (`at` itself is
/// always one, and so is `s.len()`).
///
/// The split loops advance one *character* at a time. The spec advances one
/// UTF-16 code unit, but a match on a UTF-8 string can only start on a boundary
/// anyway, so stepping by character is the same walk for every non-empty
/// separator (the code-unit behaviour matters only for the empty separator,
/// which has its own branch in `string::split_string`).



/// ES `ToString` (7.1.12) as an operation that can be abrupt.


/// ES `ToNumber` (7.1.3) as an operation that can be abrupt.


/// The preamble shared by nearly every `String.prototype` method:
/// `RequireObjectCoercible(this)` followed by `ToString(this)`.


/// `RequireString(this)` — ES 21.1.3.26 / 21.1.3.27.
///
/// `String.prototype.toString` / `valueOf` take the receiver's `[[StringData]]`
/// and **reject** everything else: `String.prototype.valueOf.call(123)` is a
/// `TypeError`, it does not coerce (that is what `string_receiver` does, and
/// why these two cannot share it).


/// ES `ToIntegerOrInfinity` (7.1.5) that propagates `ToNumber`'s abrupt
/// completion, saturating `±Infinity` to `i64` bounds.



/// ES `ToLength` (7.1.19) that propagates `ToNumber`'s abrupt completion.



/// `parseInt(string, radix)` — parses a leading integer in the given radix.
/// `encodeURI` / `encodeURIComponent` (ES 19.2.6.?) — percent-encoding of the
/// UTF-8 bytes, keeping the unescaped set the spec lists for each function.




pub use string::{
    split_string, string_constructor, string_from_char_code, string_from_code_point,
};
pub use symbol::symbol_constructor_from_description;
pub use symbol::{
    HAS_INSTANCE_SYMBOL_ID, MATCH_SYMBOL_ID, REPLACE_SYMBOL_ID, SEARCH_SYMBOL_ID,
    SPECIES_SYMBOL_ID, SPLIT_SYMBOL_ID, SYMBOL_DESCRIPTION_NATIVE, TO_PRIMITIVE_SYMBOL_ID,
    TO_STRING_TAG_SYMBOL_ID, has_instance_symbol_key, is_concat_spreadable_symbol_key,
    match_symbol_key, register_symbol_value, replace_symbol_key, search_symbol_key,
    species_symbol_key, split_symbol_key, symbol_description, symbol_to_primitive,
    symbol_value_by_id, to_primitive_symbol_key, to_string_tag_symbol_key,
};

// ─────────────────────────────────────────────────────────
// Builtins registry
// ─────────────────────────────────────────────────────────

pub struct Builtins {
    pub object_prototype: Gc<Object>,
    pub array_prototype: Gc<Object>,
    pub error_prototype: Gc<Object>,
    pub type_error_prototype: Gc<Object>,
    pub reference_error_prototype: Gc<Object>,
    pub range_error_prototype: Gc<Object>,
    pub uri_error_prototype: Gc<Object>,
    pub eval_error_prototype: Gc<Object>,
    pub syntax_error_prototype: Gc<Object>,
    pub boolean_prototype: Gc<Object>,
    pub number_prototype: Gc<Object>,
    pub string_prototype: Gc<Object>,
    pub function_prototype: Gc<Object>,
    pub symbol_prototype: Gc<Object>,
    pub map_prototype: Gc<Object>,
    pub set_prototype: Gc<Object>,
    pub weakmap_prototype: Gc<Object>,
    pub weakset_prototype: Gc<Object>,
    pub date_prototype: Gc<Object>,
    pub regexp_prototype: Gc<Object>,
    pub promise_prototype: Gc<Object>,
    // 这两个也曾缺席过那份手工断环清单（`DataView` 漏了 ⇒ 每条 test262 用例漏一整个
    // realm ⇒ 撞穿 4 GB `ulimit`、进程 SIGABRT）。现在环由堆接管 —— 它们都活在同一个
    // `Heap` 里，随 VM 析构整片释放，清单已删除。
    pub arraybuffer_prototype: Gc<Object>,
    pub dataview_prototype: Gc<Object>,
    pub iterator_prototype: Gc<Object>,
    pub array_iterator_prototype: Gc<Object>,
    pub string_iterator_prototype: Gc<Object>,
    pub map_iterator_prototype: Gc<Object>,
    pub set_iterator_prototype: Gc<Object>,
    pub generator_function_prototype: Gc<Object>,
    pub generator_prototype: Gc<Object>,
    pub throw_type_error: Gc<Object>,
}

/// 内建对象是根：它们构成整个 realm 的属性图起点。
///
/// 23 个 prototype 字段每一项都必须列到 —— 漏一个就是静默 UAF（INV-3）。
impl crate::vm::gc::Trace for Builtins {
    fn trace(&self, out: &mut crate::vm::gc::Worklist) {
        self.object_prototype.trace(out);
        self.array_prototype.trace(out);
        self.error_prototype.trace(out);
        self.type_error_prototype.trace(out);
        self.reference_error_prototype.trace(out);
        self.range_error_prototype.trace(out);
        self.uri_error_prototype.trace(out);
        self.eval_error_prototype.trace(out);
        self.syntax_error_prototype.trace(out);
        self.boolean_prototype.trace(out);
        self.number_prototype.trace(out);
        self.string_prototype.trace(out);
        self.function_prototype.trace(out);
        self.symbol_prototype.trace(out);
        self.map_prototype.trace(out);
        self.set_prototype.trace(out);
        self.weakmap_prototype.trace(out);
        self.weakset_prototype.trace(out);
        self.date_prototype.trace(out);
        self.regexp_prototype.trace(out);
        self.promise_prototype.trace(out);
        self.arraybuffer_prototype.trace(out);
        self.dataview_prototype.trace(out);
        self.iterator_prototype.trace(out);
        self.array_iterator_prototype.trace(out);
        self.string_iterator_prototype.trace(out);
        self.map_iterator_prototype.trace(out);
        self.set_iterator_prototype.trace(out);
        self.generator_function_prototype.trace(out);
        self.generator_prototype.trace(out);
        self.throw_type_error.trace(out);
    }
}

/// 一次性安装本 realm 的内建：创建原型并写入全局。
///
/// `VM` 只调用这一处，不持有 `Builtins` 类型或字段；原型表归 `Heap::realm`。
pub fn install(globals: &mut HashMap<PropertyKey, PropertyDescriptor>, heap: &mut Heap) {
    let builtins = if heap.realm().prototype("Object").is_some() {
        Builtins::from_realm(heap)
    } else {
        Builtins::new(heap)
    };
    builtins.register(globals, heap);
}

impl Builtins {
    pub fn new(heap: &mut Heap) -> Self {
        let object_proto = new_proto(heap, None);
        // ES 23.1.3：`Array.prototype` **本身就是一个 Array exotic 对象**
        // （`length` 为 0、没有索引）。以前用普通对象，于是
        // `Array.isArray(Array.prototype)` 是 false、`Array.prototype.length`
        // 是 `undefined`。与 `Boolean.prototype` / `Number.prototype` 是包装
        // 对象同一类做法。
        let array_proto = {
            let mut proto = crate::vm::object::ArrayObject::new();
            proto.set_prototype(Some(object_proto));
            heap.alloc(Object::Array(proto))
        };
        let error_proto = new_proto(heap, Some(object_proto));
        let type_error_proto = new_proto(heap, Some(error_proto));
        let reference_error_proto = new_proto(heap, Some(error_proto));
        let range_error_proto = new_proto(heap, Some(error_proto));
        let uri_error_proto = new_proto(heap, Some(error_proto));
        let eval_error_proto = new_proto(heap, Some(error_proto));
        let syntax_error_proto = new_proto(heap, Some(error_proto));
        // ES 19.3.3 / 20.1.3 / 21.1.3：`Boolean.prototype` / `Number.prototype` /
        // `String.prototype` **本身**就是带内部槽的包装对象
        // （[[BooleanData]] = false / [[NumberData]] = +0 / [[StringData]] = ""）。
        // 以前用普通 `ProtoObject`，于是它们的 `toString()` 落到
        // `Object.prototype.toString` 变成 "[object Object]"，整族用例失败。
        // `String.prototype` 同时继承 String exotic 的虚拟索引/length 语义
        // （length 0、无索引），`PrimitiveWrapperObject` 已经实现。
        let boolean_proto = heap.alloc(Object::PrimitiveWrapper(
            crate::vm::object::PrimitiveWrapperObject::new(Value::Bool(false), Some(object_proto)),
        ));
        let number_proto = heap.alloc(Object::PrimitiveWrapper(
            crate::vm::object::PrimitiveWrapperObject::new(Value::Number(0.0), Some(object_proto)),
        ));
        let string_proto = heap.alloc(Object::PrimitiveWrapper(
            crate::vm::object::PrimitiveWrapperObject::new(Value::string(""), Some(object_proto)),
        ));
        // ES 19.2.3：`Function.prototype` 本身是一个**函数**，不是普通对象。
        let function_proto = heap.alloc(Object::NativeFunction(
            crate::vm::object::NativeFunctionObject::new(FUNCTION_PROTO_NATIVE, crate::vm::native::NativeEntry::VmSpecial(
                    crate::vm::native::SpecialOp::FunctionProto,
                ), 0, ""),
        ));
        let _ = function_proto.borrow_mut().set_prototype(Some(object_proto));
        let iterator_proto = new_proto(heap, Some(object_proto));
        let array_iterator_proto = new_proto(heap, Some(iterator_proto));
        let string_iterator_proto = new_proto(heap, Some(iterator_proto));
        let map_iterator_proto = new_proto(heap, Some(iterator_proto));
        let set_iterator_proto = new_proto(heap, Some(iterator_proto));
        let generator_function_proto = new_proto(heap, Some(function_proto));
        let generator_proto = new_proto(heap, Some(iterator_proto));
        let symbol_proto = new_proto(heap, Some(object_proto));
        let map_proto = new_proto(heap, Some(object_proto));
        let set_proto = new_proto(heap, Some(object_proto));
        let weakmap_proto = new_proto(heap, Some(object_proto));
        let weakset_proto = new_proto(heap, Some(object_proto));
        let date_proto = new_proto(heap, Some(object_proto));
        let regexp_proto = new_proto(heap, Some(object_proto));
        let promise_proto = new_proto(heap, Some(object_proto));
        // Empty prototypes created up front and stored as fields so `teardown` can
        // break their `prototype ⇄ constructor` cycle. (See the comment on the
        // `arraybuffer_prototype` field.)
        let arraybuffer_proto = new_proto(heap, Some(object_proto));
        let dataview_proto = new_proto(heap, Some(object_proto));

        // Needed before any built-in function object is created: every one of
        // them inherits from `Function.prototype`.
        register_wrapper_prototype(heap, "Function", function_proto);

        // ES 9.2.7: one %ThrowTypeError% per realm, shared by
        // Function.prototype.caller/arguments and strict arguments.callee.
        let throw_type_error = {
            let value = Value::Object(heap.alloc(Object::NativeFunction(
                crate::vm::object::NativeFunctionObject::new(
                    FUNCTION_THROW_TYPE_ERROR_NATIVE,
                    crate::vm::native::NativeEntry::VmSpecial(
                        crate::vm::native::SpecialOp::ThrowTypeError,
                    ),
                    0,
                    "",
                ),
            )));
            let Value::Object(gc) = value else {
                unreachable!("NativeFunctionObject is an object")
            };
            {
                let mut obj = gc.borrow_mut();
                let frozen_meta = |value: Value| PropertyDescriptor {
                    value,
                    writable: false,
                    enumerable: false,
                    configurable: false,
                    getter: None,
                    setter: None,
                };
                let _ = obj.define_property(
                    heap,
                    PropertyKey::well_known("length").expect("well-known name"),
                    frozen_meta(Value::Number(0.0)),
                );
                let _ = obj.define_property(
                    heap,
                    PropertyKey::well_known("name").expect("well-known name"),
                    frozen_meta(Value::string("")),
                );
                obj.freeze();
            }
            gc
        };

        // Set up Function.prototype with standard methods
        setup_function_prototype(&function_proto, heap, &throw_type_error);

        Self {
            object_prototype: object_proto,
            array_prototype: array_proto,
            error_prototype: error_proto,
            type_error_prototype: type_error_proto,
            reference_error_prototype: reference_error_proto,
            range_error_prototype: range_error_proto,
            uri_error_prototype: uri_error_proto,
            eval_error_prototype: eval_error_proto,
            syntax_error_prototype: syntax_error_proto,
            boolean_prototype: boolean_proto,
            number_prototype: number_proto,
            string_prototype: string_proto,
            function_prototype: function_proto,
            symbol_prototype: symbol_proto,
            map_prototype: map_proto,
            set_prototype: set_proto,
            weakmap_prototype: weakmap_proto,
            weakset_prototype: weakset_proto,
            date_prototype: date_proto,
            regexp_prototype: regexp_proto,
            promise_prototype: promise_proto,
            arraybuffer_prototype: arraybuffer_proto,
            dataview_prototype: dataview_proto,
            iterator_prototype: iterator_proto,
            array_iterator_prototype: array_iterator_proto,
            string_iterator_prototype: string_iterator_proto,
            map_iterator_prototype: map_iterator_proto,
            set_iterator_prototype: set_iterator_proto,
            generator_function_prototype: generator_function_proto,
            generator_prototype: generator_proto,
            throw_type_error,
        }
    }

    /// Wire up the two sides of a constructor/prototype pair.
    ///
    /// `with_prototype` only sets the constructor's `[[Prototype]]` slot, so
    /// both cross-references have to be installed explicitly:
    /// `C.prototype === proto` (needed by `Object.prototype.toString.call(x)`)
    /// and `proto.constructor === C` (needed by `assert.throws`, which compares
    /// a caught error's `constructor` against `TypeError` and friends).
    fn link_constructor_prototype(
        heap: &mut Heap,
        fn_val: &Value,
        proto: &Gc<Object>,
        construct: NativeConstruct,
    ) {
        if let Value::Object(obj_ref) = fn_val {
            let desc = constructor_prototype_descriptor(Value::Object(*proto));
            let mut borrowed = obj_ref.borrow_mut();
            let _ = borrowed.define_property(
                heap,
                PropertyKey::well_known("prototype").expect("well-known name"),
                desc,
            );
            // 走到这里的都是构造器，标记 [[Construct]]。Symbol 也在这里登记：
            // 它的 [[Construct]] 存在但直接抛 TypeError（见 NativeConstruct::Symbol）。
            if let Object::NativeFunction(nf) = &mut *borrowed {
                nf.set_constructible(true);
                nf.set_construct(construct);
            }
        }
        let _ = proto.borrow_mut().define_property(heap, PropertyKey::well_known("constructor").expect("well-known name"),
            method_descriptor(fn_val.clone()),
        );
    }

    /// 从本堆 realm 复用已有原型，保证跨 `run` 的身份稳定。
    fn from_realm(heap: &Heap) -> Self {
        let object_prototype = heap
            .realm()
            .prototype("Object")
            .expect("installed Object.prototype");
        let get = |name: &'static str| heap.realm().prototype(name).unwrap_or(object_prototype);
        Self {
            object_prototype,
            array_prototype: get("Array"),
            error_prototype: get("Error"),
            type_error_prototype: get("TypeError"),
            reference_error_prototype: get("ReferenceError"),
            range_error_prototype: get("RangeError"),
            uri_error_prototype: get("URIError"),
            eval_error_prototype: get("EvalError"),
            syntax_error_prototype: get("SyntaxError"),
            boolean_prototype: get("Boolean"),
            number_prototype: get("Number"),
            string_prototype: get("String"),
            function_prototype: get("Function"),
            symbol_prototype: get("Symbol"),
            map_prototype: get("Map"),
            set_prototype: get("Set"),
            weakmap_prototype: get("WeakMap"),
            weakset_prototype: get("WeakSet"),
            date_prototype: get("Date"),
            regexp_prototype: get("RegExp"),
            promise_prototype: get("Promise"),
            arraybuffer_prototype: get("ArrayBuffer"),
            dataview_prototype: get("DataView"),
            iterator_prototype: get("IteratorPrototype"),
            array_iterator_prototype: get("ArrayIteratorPrototype"),
            string_iterator_prototype: get("StringIteratorPrototype"),
            map_iterator_prototype: get("MapIteratorPrototype"),
            set_iterator_prototype: get("SetIteratorPrototype"),
            generator_function_prototype: get("GeneratorFunctionPrototype"),
            generator_prototype: get("GeneratorPrototype"),
            throw_type_error: heap
                .realm()
                .intrinsic("ThrowTypeError")
                .expect("installed %ThrowTypeError%"),
        }
    }

    pub fn register(
        &self,
        globals: &mut HashMap<PropertyKey, PropertyDescriptor>,
        heap: &mut Heap,
    ) {
        use crate::vm::object::NativeFunctionObject;

        // ES 只给部分内建原型定义 @@toStringTag。NativeError 子类原型
        // 故意没有（TypeError 实例仍是 "[object Error]"）。
        for (proto, tag) in [
            (self.promise_prototype, "Promise"),
            (self.weakmap_prototype, "WeakMap"),
            (self.weakset_prototype, "WeakSet"),
            (self.map_prototype, "Map"),
            (self.set_prototype, "Set"),
        ] {
            let _ = proto.borrow_mut().define_property(
                heap,
                to_string_tag_symbol_key(),
                PropertyDescriptor {
                    value: Value::string(tag),
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    getter: None,
                    setter: None,
                },
            );
        }

        register_wrapper_prototype(heap, "IteratorPrototype", self.iterator_prototype);
        register_wrapper_prototype(
            heap,
            "ArrayIteratorPrototype",
            self.array_iterator_prototype,
        );
        register_wrapper_prototype(
            heap,
            "StringIteratorPrototype",
            self.string_iterator_prototype,
        );
        register_wrapper_prototype(heap, "MapIteratorPrototype", self.map_iterator_prototype);
        register_wrapper_prototype(heap, "SetIteratorPrototype", self.set_iterator_prototype);
        register_wrapper_prototype(
            heap,
            "GeneratorFunctionPrototype",
            self.generator_function_prototype,
        );
        register_wrapper_prototype(heap, "GeneratorPrototype", self.generator_prototype);
        heap.realm_mut()
            .register_intrinsic("ThrowTypeError", self.throw_type_error);
        iterator::register_iterator_prototypes(
            heap,
            iterator::IteratorPrototypes {
                iterator: &self.iterator_prototype,
                array: &self.array_iterator_prototype,
                string: &self.string_iterator_prototype,
                map: &self.map_iterator_prototype,
                set: &self.set_iterator_prototype,
                generator_function: &self.generator_function_prototype,
                generator: &self.generator_prototype,
            },
        );

        let object_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("Object", NativeEntry::Builtin(GlobalBuiltin::Object), 1, "Object"),
        )));
        object::register_object_statics(&object_fn_val, self, heap);
        Self::link_constructor_prototype(heap, &object_fn_val, &self.object_prototype, NativeConstruct::Object);
        object::register_object_prototype(&self.object_prototype, &object_fn_val, heap);
        globals.insert(PropertyKey::intern(heap, "Object"), method_descriptor(object_fn_val));

        let array_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("Array", NativeEntry::Builtin(GlobalBuiltin::Array), 1, "Array"),
        )));
        array::register_array_prototype(&self.array_prototype, heap);
        array::register_array_statics(&array_fn_val, heap);
        Self::link_constructor_prototype(heap, &array_fn_val, &self.array_prototype, NativeConstruct::Array);
        globals.insert(PropertyKey::intern(heap, "Array"), method_descriptor(array_fn_val));

        // Error constructors with prototype property setup
        let error_constructors = [
            (ErrorType::Error, self.error_prototype),
            (ErrorType::TypeError, self.type_error_prototype),
            (ErrorType::ReferenceError, self.reference_error_prototype),
            (ErrorType::RangeError, self.range_error_prototype),
            (ErrorType::URIError, self.uri_error_prototype),
            (ErrorType::EvalError, self.eval_error_prototype),
            (ErrorType::SyntaxError, self.syntax_error_prototype),
        ];

        let mut error_ctor: Option<crate::vm::gc::Gc<Object>> = None;
        for (kind, proto) in error_constructors {
            let name = kind.name();
            let fn_val = Value::Object(heap.alloc(Object::NativeFunction(
                NativeFunctionObject::new(name, VmSlot::ErrorCtor(kind).entry(), 1, name.to_string()),
            )));
            // ES 20.5.6.2：%TypeError% 等 NativeError 构造器的 [[Prototype]]
            // 是 %Error%，不是 %Function.prototype%。
            if kind != ErrorType::Error {
                if let (Value::Object(obj_ref), Some(base)) = (&fn_val, error_ctor) {
                    obj_ref.borrow_mut().set_prototype(Some(base));
                }
            }

            Self::link_constructor_prototype(heap, &fn_val, &proto, NativeConstruct::Error(kind));
            if kind == ErrorType::Error {
                if let Value::Object(obj_ref) = &fn_val {
                    error_ctor = Some(*obj_ref);
                }
                // `Error.isError(value)`: true for objects carrying
                // `[[ErrorData]]`, which the engine marks with the `[[Class]]`
                // "Error" (that is also what `Object.prototype.toString`
                // reports).
                set_static_method_impl(
                    &fn_val,
                    "isError",
                    heap,
                    crate::vm::native::NativeEntry::Heap(|_h, _t, args| {
                        Ok(Value::Bool(matches!(
                            args.first(),
                            Some(Value::Object(o)) if o.borrow().class_name() == "Error"
                        )))
                    }),
                0, "isError");
            }
            globals.insert(PropertyKey::intern(heap, name), method_descriptor(fn_val));
        }

        // Setup Error.prototype methods, then the `name` own property of each
        // native error prototype (`TypeError.prototype.name === "TypeError"`;
        // everything else is inherited from `Error.prototype`).
        error::setup_error_prototype(&self.error_prototype, self, heap);
        for (name, proto) in [
            ("TypeError", &self.type_error_prototype),
            ("ReferenceError", &self.reference_error_prototype),
            ("RangeError", &self.range_error_prototype),
            ("URIError", &self.uri_error_prototype),
            ("EvalError", &self.eval_error_prototype),
            ("SyntaxError", &self.syntax_error_prototype),
        ] {
            error::setup_native_error_prototype(heap, proto, name);
        }

        // Register `Symbol.iterator` on the natively iterable prototypes.
        //
        // For an array it *is* `Array.prototype.values` — the very same function
        // object (ES 23.1.3.30: "the initial value of the @@iterator property is
        // the %Array.prototype.values% intrinsic object"). Registering a
        // separate factory made `Array.prototype[Symbol.iterator] ===
        // Array.prototype.values` false and made
        // `Array.prototype[Symbol.iterator].call(o)` unreachable, since the
        // factory expects its receiver to already carry the method.
        //
        // A string gets its own function: it iterates code points, not indices.
        // Both are dispatched by name in `call_native_by_name` / recognized by
        // `make_iterator` as the built-in factory.
        // The read has to end before the write: `borrow()` in an `if let`
        // scrutinee lives for the whole body.
        let array_values_fn = self
            .array_prototype
            .borrow()
            .property_get(&PropertyKey::well_known("values").expect("well-known name"))
            .map(|desc| desc.value);
        if let Some(values_fn) = array_values_fn {
            let _ = self.array_prototype.borrow_mut().define_property(heap, crate::vm::iterator::iterator_symbol_key(),
                method_descriptor(values_fn),
            );
        }
        let string_iterator_fn = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new(crate::vm::iterator::ITERATOR_NATIVE_NAME, crate::vm::native::NativeEntry::VmSpecial(
                    crate::vm::native::SpecialOp::StringIteratorFactory,
                ), 0, "[Symbol.iterator]"),
        )));
        let _ = self.string_prototype.borrow_mut().define_property(heap, crate::vm::iterator::iterator_symbol_key(),
            method_descriptor(string_iterator_fn),
        );

        let bool_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("Boolean", NativeEntry::Builtin(GlobalBuiltin::Boolean), 1, "Boolean"),
        )));
        boolean::register_boolean_prototype(&self.boolean_prototype, heap);
        Self::link_constructor_prototype(heap, &bool_fn_val, &self.boolean_prototype, NativeConstruct::Boolean);
        globals.insert(PropertyKey::intern(heap, "Boolean"), method_descriptor(bool_fn_val));

        // B1：全局 parseInt / parseFloat 与 Number 静态属性共享同一个函数对象。
        // isNaN / isFinite 不在此列 —— Number 版本语义不同（不做 ToNumber）。
        let shared_number_fns: [(&str, Value); 2] = [
            ("parseInt", Value::Object(heap.alloc(Object::NativeFunction(
                NativeFunctionObject::new("parseInt", NativeEntry::Builtin(GlobalBuiltin::ParseInt), 2, "parseInt"),
            )))),
            ("parseFloat", Value::Object(heap.alloc(Object::NativeFunction(
                NativeFunctionObject::new("parseFloat", NativeEntry::Builtin(GlobalBuiltin::ParseFloat), 1, "parseFloat"),
            )))),
        ];
        for (name, value) in &shared_number_fns {
            globals.insert(PropertyKey::intern(heap, name), method_descriptor(value.clone()));
        }

        let number_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("Number", crate::vm::native::VmSlot::NumberCtor.entry(), 1, "Number"),
        )));
        number::register_number_statics(&number_fn_val, &self.number_prototype, heap, &shared_number_fns);
        number::register_number_prototype(&self.number_prototype, heap);
        Self::link_constructor_prototype(heap, &number_fn_val, &self.number_prototype, NativeConstruct::Number);
        globals.insert(PropertyKey::intern(heap, "Number"), method_descriptor(number_fn_val));

        let string_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("String", crate::vm::native::NativeEntry::VmSpecial(
                    crate::vm::native::SpecialOp::StringCtor,
                ), 1, "String"),
        )));
        string::register_string_prototype(&self.string_prototype, heap);
        string::register_string_statics(&string_fn_val, heap);
        Self::link_constructor_prototype(heap, &string_fn_val, &self.string_prototype, NativeConstruct::String);
        globals.insert(PropertyKey::intern(heap, "String"), method_descriptor(string_fn_val));

        let function_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("Function", NativeEntry::Builtin(GlobalBuiltin::Function), 1, "Function"),
        )));
        function::register_function_statics(&function_fn_val, &self.function_prototype, heap);
        Self::link_constructor_prototype(heap, &function_fn_val, &self.function_prototype, NativeConstruct::Function);
        globals.insert(PropertyKey::intern(heap, "Function"), method_descriptor(function_fn_val));

        // Symbol constructor
        let symbol_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("Symbol", NativeEntry::Builtin(GlobalBuiltin::Symbol), 0, "Symbol"),
        )));
        symbol::register_symbol_statics(&symbol_fn_val, &self.symbol_prototype, heap);
        symbol::register_symbol_prototype(&self.symbol_prototype, heap);
        // ES 19.4.1：Symbol 有 [[Construct]]（IsConstructor 为真，也可作为
        // `extends` 目标），但该内部方法无条件 TypeError。用独立的
        // `NativeConstruct::Symbol` 把它与“根本没有 [[Construct]] 的 None”区分开。
        Self::link_constructor_prototype(heap, &symbol_fn_val, &self.symbol_prototype, NativeConstruct::Symbol);

        // `ArrayBuffer` and the TypedArray views (ES 25.1 / 23.2). The
        // constructors are dispatched by the VM: `new Uint8Array(buf)` builds a
        // *view* over an existing buffer, and `new Uint8Array(4)` one over a fresh
        // one — the prototype comes from `newTarget`, so the builtin layer gets it
        // handed in.
        let ab_proto = self.arraybuffer_prototype;
        let ab_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("ArrayBuffer", NativeEntry::Vm(crate::vm::native::requires_new), 0, "ArrayBuffer"),
        )));
        typedarray::register_arraybuffer_prototype(&ab_proto, heap);
        Self::link_constructor_prototype(heap, &ab_fn_val, &ab_proto, NativeConstruct::ArrayBuffer);
        set_static_method_impl(
            &ab_fn_val,
            "isView",
            heap,
            crate::vm::native::NativeEntry::Heap(|_h, _t, args| {
                typedarray::arraybuffer_is_view(args)
            }),
        0, "isView");
        globals.insert(PropertyKey::intern(heap, "ArrayBuffer"), method_descriptor(ab_fn_val));

        // `DataView` (ES 25.3): a byte-addressable view over an `ArrayBuffer`.
        let dv_proto = self.dataview_prototype;
        let dv_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            // ES 17 / 24.2.2.1：DataView(buffer [, byteOffset [, byteLength]])，
            // `length` 是 1。
            NativeFunctionObject::new("DataView", NativeEntry::Vm(crate::vm::native::requires_new), 1, "DataView"),
        )));
        typedarray::register_dataview_prototype(&dv_proto, heap);
        Self::link_constructor_prototype(heap, &dv_fn_val, &dv_proto, NativeConstruct::DataView);
        globals.insert(PropertyKey::intern(heap, "DataView"), method_descriptor(dv_fn_val));

        // ── `%TypedArray%`（ES 22.2.1）──
        //
        // 八个视图构造器的 `[[Prototype]]`，其 `.prototype` 承载全部共享方法。
        // **它是内建，不是全局变量** —— ES 里没有 `TypedArray` 这个全局；test262
        // 通过 `Object.getPrototypeOf(Uint8Array)` 取到它
        // （`harness/testTypedArray.js` 就是这么定义的）。
        //
        // 以前这个基类根本不存在：每个视图 prototype 直接挂 `Object.prototype`，
        // 共享方法在八个 prototype 上各注册一份。于是 `built-ins/TypedArray` 整批
        // 用例拿不到 `%TypedArray%`（实测 882 条失败，`Symbol.species/*` 报
        // "Cannot read properties of undefined (reading 'get')"）。
        let ta_proto = new_proto(heap, Some(self.object_prototype));
        // 共享方法在基类上注册一份；具体 prototype 仍各自持有一份（历史行为，
        // 与 `%TypedArray%.prototype` 上的重复，留待去重）。
        typedarray::register_typedarray_prototype(&ta_proto, heap);
        let ta_ctor = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("TypedArray", NativeEntry::Vm(crate::vm::native::requires_new), 0, "TypedArray"),
        )));
        Self::link_constructor_prototype(heap, &ta_ctor, &ta_proto, NativeConstruct::None);
        // `%TypedArray%.from` / `%TypedArray%.of`（22.2.2.1 / 22.2.2.2）：要迭代、
        // 可能回调、还要 `new C(len)`，实现在 VM。八个具体构造器经
        // `[[Prototype]]` 继承即可，不必各自再登记一份。
        use crate::vm::native::VmSlot;
        set_static_method_arity_impl(&ta_ctor, "from", heap, 1, VmSlot::TypedArrayFrom.entry(), "from");
        set_static_method_impl(&ta_ctor, "of", heap, VmSlot::TypedArrayOf.entry(), 0, "of");
        let ta_ctor_gc = match &ta_ctor {
            Value::Object(g) => *g,
            _ => unreachable!("刚分配的构造器"),
        };
        if let Value::Object(ta_obj) = &ta_ctor {
            // `%TypedArray%[Symbol.species]`（22.2.2.4）：返回接收者的取值器，
            // `length` 0、`configurable` true、`set` 为 undefined。
            let species_getter = Value::Object(heap.alloc(Object::NativeFunction(
                NativeFunctionObject::new(typedarray::TA_SPECIES_NATIVE, crate::vm::native::NativeEntry::VmSpecial(crate::vm::native::SpecialOp::Species), 0, "get [Symbol.species]"),
            )));
            let _ = ta_obj.borrow_mut().define_property(heap, species_symbol_key(),
                PropertyDescriptor {
                    value: Value::Undefined,
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    getter: Some(species_getter),
                    setter: None,
                },
            );
        }

        for kind in typedarray::TYPED_ARRAY_KINDS {
            let name = kind.name();
            // 具体 prototype 继承 `%TypedArray%.prototype`，而非 `Object.prototype`。
            let proto = new_proto(heap, Some(ta_proto));
            let ctor_val = Value::Object(heap.alloc(Object::NativeFunction(
            // ES 17 / 23.2.5.1：具体构造器的 `length` 是 3
            // (buffer, byteOffset, byteLength)。
            NativeFunctionObject::new(name, NativeEntry::Vm(crate::vm::native::requires_new), 3, name.to_string()),
            )));
            // 构造器的 `[[Prototype]]` 指向 `%TypedArray%` —— `Object
            // .getPrototypeOf(Uint8Array)` 必须拿到它。
            if let Value::Object(ctor_gc) = &ctor_val {
                ctor_gc.borrow_mut().set_prototype(Some(ta_ctor_gc));
            }
            // 共享方法**不再**在这里注册 —— 它们在 `%TypedArray%.prototype` 上，
            // 具体 prototype 经原型链继承。这里只放与类型有关的 `BYTES_PER_ELEMENT`。
            typedarray::register_typedarray_bytes_per_element(heap, kind, &proto);
            Self::link_constructor_prototype(heap, &ctor_val, &proto, NativeConstruct::TypedArray(kind));
            // `Uint8Array.BYTES_PER_ELEMENT` (ES 23.2.5.3), read-only.
            if let Value::Object(ctor_obj) = &ctor_val {
                let _ = ctor_obj.borrow_mut().define_property(heap, PropertyKey::well_known("BYTES_PER_ELEMENT").expect("well-known name"),
                    PropertyDescriptor {
                        value: Value::Number(kind.bytes_per_element() as f64),
                        writable: false,
                        enumerable: false,
                        configurable: false,
                        getter: None,
                        setter: None,
                    },
                );
                // `Uint8Array[Symbol.species]` (ES 23.2.2.2)：返回接收者的取值器。
                // `slice` / `subarray` / `map` 都要查它，缺了就整批用例失败
                // （实测 TypedArray 套件的 Symbol.species/* 全败，报
                // "Cannot read properties of undefined (reading 'get')"）。
                let species_getter = Value::Object(heap.alloc(Object::NativeFunction(
                    NativeFunctionObject::new(typedarray::TA_SPECIES_NATIVE, crate::vm::native::NativeEntry::VmSpecial(
                            crate::vm::native::SpecialOp::Species,
                        ), 0, "get [Symbol.species]"),
                )));
                let _ = ctor_obj.borrow_mut().define_property(heap, species_symbol_key(),
                    PropertyDescriptor {
                        value: Value::Undefined,
                        writable: false,
                        enumerable: false,
                        configurable: true,
                        getter: Some(species_getter),
                        setter: None,
                    },
                );
            }
            globals.insert(PropertyKey::intern(heap, name), method_descriptor(ctor_val));
        }

        // `Map` (ES 23.1). The constructor itself is dispatched by the VM:
        // `new Map(iterable)` has to drive the iterator protocol, and calling
        // it without `new` is a TypeError.
        let map_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("Map", NativeEntry::Builtin(GlobalBuiltin::Map), 0, "Map"),
        )));
        map::register_map_prototype(&self.map_prototype, heap);
        Self::link_constructor_prototype(heap, &map_fn_val, &self.map_prototype, NativeConstruct::Map);
        // `%Map.prototype.entries%` and `Map.prototype[Symbol.iterator]` are
        // the same object (ES 23.1.3.4), which also makes `for (x of map)`
        // reach the VM through the ordinary `GetMethod` lookup.
        let entries_fn = self
            .map_prototype
            .borrow()
            .property_get(&PropertyKey::well_known("entries").expect("well-known name"))
            .map(|desc| desc.value);
        if let Some(entries_fn) = entries_fn {
            let _ = self.map_prototype.borrow_mut().define_property(heap, crate::vm::iterator::iterator_symbol_key(),
                method_descriptor(entries_fn),
            );
        }
        // `Map.groupBy` (ES2024 `array-grouping`) — iterates + calls back。
        set_static_method_impl(
            &map_fn_val,
            "groupBy",
            heap,
            crate::vm::native::VmSlot::MapGroupBy.entry(),
        0, "groupBy");
        register_wrapper_prototype(heap, "Map", self.map_prototype);
        // `Map[Symbol.species]` is an accessor returning its receiver
        // (ES 23.1.2.2); like `Array`'s, the getter is dispatched by the VM.
        let species_getter = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new(map::MAP_SPECIES_NATIVE, crate::vm::native::NativeEntry::VmSpecial(crate::vm::native::SpecialOp::Species), 0, "get [Symbol.species]"),
        )));
        if let Value::Object(map_obj) = &map_fn_val {
            let _ = map_obj.borrow_mut().define_property(heap, species_symbol_key(),
                PropertyDescriptor {
                    value: Value::Undefined,
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    getter: Some(species_getter),
                    setter: None,
                },
            );
        }
        globals.insert(PropertyKey::intern(heap, "Map"), method_descriptor(map_fn_val));

        // `Set` (ES 23.2) — same shape as `Map`; the constructor is the VM's
        // (`new Set(iterable)` drives the iteration protocol, `Set()` without
        // `new` is a TypeError).
        let set_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("Set", NativeEntry::Builtin(GlobalBuiltin::Set), 0, "Set"),
        )));
        set::register_set_prototype(&self.set_prototype, heap);
        Self::link_constructor_prototype(heap, &set_fn_val, &self.set_prototype, NativeConstruct::Set);
        // `Set.prototype.keys` and `Set.prototype[Symbol.iterator]` are the
        // *same* function object, namely `Set.prototype.values` (ES 23.2.3.10).
        let set_values_fn = self
            .set_prototype
            .borrow()
            .property_get(&PropertyKey::well_known("values").expect("well-known name"))
            .map(|desc| desc.value);
        if let Some(values_fn) = set_values_fn {
            {
                let mut proto = self.set_prototype.borrow_mut();
                let _ = proto.define_property(heap, PropertyKey::well_known("keys").expect("well-known name"),
                    method_descriptor(values_fn.clone()),
                );
                let _ = proto.define_property(heap, crate::vm::iterator::iterator_symbol_key(),
                    method_descriptor(values_fn),
                );
            }
        }
        register_wrapper_prototype(heap, "Set", self.set_prototype);
        // `Set[Symbol.species]` (ES 23.2.2.2), mirroring `Map`'s accessor.
        let set_species_getter = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new(set::SET_SPECIES_NATIVE, crate::vm::native::NativeEntry::VmSpecial(crate::vm::native::SpecialOp::Species), 0, "get [Symbol.species]"),
        )));
        if let Value::Object(set_obj) = &set_fn_val {
            let _ = set_obj.borrow_mut().define_property(heap, species_symbol_key(),
                PropertyDescriptor {
                    value: Value::Undefined,
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    getter: Some(set_species_getter),
                    setter: None,
                },
            );
        }
        globals.insert(PropertyKey::intern(heap, "Set"), method_descriptor(set_fn_val));

        // `WeakMap` / `WeakSet` (ES 23.3 / 23.4): four and three methods
        // respectively, no `size`, no iteration. The constructors are the VM's
        // (`new WeakMap(iterable)` drives the iteration protocol).
        let weakmap_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("WeakMap", NativeEntry::Builtin(GlobalBuiltin::WeakMap), 0, "WeakMap"),
        )));
        weak::register_weakmap_prototype(&self.weakmap_prototype, heap);
        Self::link_constructor_prototype(heap, &weakmap_fn_val, &self.weakmap_prototype, NativeConstruct::WeakMap);
        register_wrapper_prototype(heap, "WeakMap", self.weakmap_prototype);
        globals.insert(PropertyKey::intern(heap, "WeakMap"), method_descriptor(weakmap_fn_val));

        let weakset_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("WeakSet", NativeEntry::Builtin(GlobalBuiltin::WeakSet), 0, "WeakSet"),
        )));
        weak::register_weakset_prototype(&self.weakset_prototype, heap);
        Self::link_constructor_prototype(heap, &weakset_fn_val, &self.weakset_prototype, NativeConstruct::WeakSet);
        register_wrapper_prototype(heap, "WeakSet", self.weakset_prototype);
        globals.insert(PropertyKey::intern(heap, "WeakSet"), method_descriptor(weakset_fn_val));

        // Well-known symbols (ES6 §19.4.2): `Symbol.iterator` is required by
        // the iteration protocol; `toPrimitive` / `toStringTag` / `hasInstance`
        // are honoured by `ToPrimitive`, `Object.prototype.toString` and
        // `instanceof`; the rest are registered for property lookups.
        // The *properties of the Symbol constructor* are string-keyed
        // (`Symbol.iterator` reads the "iterator" property); their VALUES are
        // the well-known symbol values used as property keys elsewhere.
        let well_known: [(&str, u64, &str); 15] = [
            ("iterator", crate::vm::iterator::ITERATOR_SYMBOL_ID, "Symbol.iterator"),
            ("asyncIterator", 0xFFFF_FFFF_FFFF_0001, "Symbol.asyncIterator"),
            ("hasInstance", symbol::HAS_INSTANCE_SYMBOL_ID, "Symbol.hasInstance"),
            ("isConcatSpreadable", symbol::IS_CONCAT_SPREADABLE_SYMBOL_ID, "Symbol.isConcatSpreadable"),
            ("toPrimitive", symbol::TO_PRIMITIVE_SYMBOL_ID, "Symbol.toPrimitive"),
            ("toStringTag", symbol::TO_STRING_TAG_SYMBOL_ID, "Symbol.toStringTag"),
            ("species", symbol::SPECIES_SYMBOL_ID, "Symbol.species"),
            ("unscopables", 0xFFFF_FFFF_FFFF_0007, "Symbol.unscopables"),
            ("match", symbol::MATCH_SYMBOL_ID, "Symbol.match"),
            ("matchAll", 0xFFFF_FFFF_FFFF_0009, "Symbol.matchAll"),
            ("replace", symbol::REPLACE_SYMBOL_ID, "Symbol.replace"),
            ("search", symbol::SEARCH_SYMBOL_ID, "Symbol.search"),
            ("split", symbol::SPLIT_SYMBOL_ID, "Symbol.split"),
            ("dispose", 0xFFFF_FFFF_FFFF_000D, "Symbol.dispose"),
            ("asyncDispose", 0xFFFF_FFFF_FFFF_000E, "Symbol.asyncDispose"),
        ];
        if let Value::Object(symbol_obj) = &symbol_fn_val {
            for (name, id, description) in well_known {
                let symbol = Value::Symbol(Rc::new(crate::vm::value::SymbolData::new(
                    Some(description.to_string()),
                    id,
                )));
                symbol::register_symbol_value(&symbol);
                // Well-known symbols are non-writable, non-enumerable and
                // non-configurable (ES 19.4.2.1).
                let desc = PropertyDescriptor {
                    value: symbol,
                    writable: false,
                    enumerable: false,
                    configurable: false,
                    getter: None,
                    setter: None,
                };
                let key = PropertyKey::intern(heap, name);
                let _ = symbol_obj.borrow_mut().define_property(heap, key, desc);
            }
        }
        globals.insert(PropertyKey::intern(heap, "Symbol"), method_descriptor(symbol_fn_val));

        // `Math` — a plain namespace object of numeric helpers.
        globals.insert(PropertyKey::intern(heap, "Math"), method_descriptor(math::create_math_object(heap)));
        // `console` — a host object, not part of ES, but the one thing a script
        // cannot do without: without it the only way to observe a value is to
        // `throw` it.
        // `Reflect` (ES 28.1) — the internal methods as functions. Registered
        // before `Proxy` exists on purpose: a proxy handler *is* this list, and
        // building it first is what keeps the proxy work from re-inventing it.
        globals.insert(PropertyKey::intern(heap, "Reflect"), method_descriptor(reflect::create_reflect_object(heap)));
        // `Proxy` (ES 28.2): the exotic object is inert until something operates on
        // it, and every operation is a trap lookup — so the constructor only checks
        // its two arguments and the VM does the rest (`new Proxy(t, h)` and
        // `Proxy.revocable`). No `prototype`: instances inherit from the target.
        globals.insert(PropertyKey::intern(heap, "Proxy"), method_descriptor(proxy::create_proxy_constructor(heap)));

        // `Date`: everyday scripts need wall-clock time. `new Date(...)` builds
        // the object in the VM (`Date()` without `new` answers a *string*, so
        // the two cannot share `call_native`).
        let date_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            // ES 17 / 21.4.2: the Date constructor's `length` is 7 (the number
            // of calendar components it accepts).
            NativeFunctionObject::new("Date", NativeEntry::Builtin(GlobalBuiltin::Date), 7, "Date"),
        )));
        date::register_date_prototype(&self.date_prototype, heap);
        date::register_date_statics(&date_fn_val, heap);
        Self::link_constructor_prototype(heap, &date_fn_val, &self.date_prototype, NativeConstruct::Date);
        register_wrapper_prototype(heap, "Date", self.date_prototype);
        globals.insert(PropertyKey::intern(heap, "Date"), method_descriptor(date_fn_val));

        // `RegExp`: the matcher lives in `vm::object::RegExpObject` (a
        // `regex::Regex`). `RegExp(...)` answers an object whether or not it is
        // called with `new`, so `call_native` can serve both paths.
        let regexp_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("RegExp", NativeEntry::Builtin(GlobalBuiltin::RegExp), 0, "RegExp"),
        )));
        regexp::register_regexp_prototype(&self.regexp_prototype, heap);
        // `RegExp[Symbol.species]` (ES 22.2.2.2) is an accessor returning its
        // receiver. Subclasses inherit it, which is what makes
        // `class MyRegExp extends RegExp {}` answer `MyRegExp` for its species.
        let regexp_species_getter = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new(REGEXP_SPECIES_NATIVE, crate::vm::native::NativeEntry::VmSpecial(crate::vm::native::SpecialOp::Species), 0, "get [Symbol.species]"),
        )));
        if let Value::Object(regexp_obj) = &regexp_fn_val {
            let _ = regexp_obj.borrow_mut().define_property(heap, species_symbol_key(),
                PropertyDescriptor {
                    value: Value::Undefined,
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    getter: Some(regexp_species_getter),
                    setter: None,
                },
            );
        }
        Self::link_constructor_prototype(heap, &regexp_fn_val, &self.regexp_prototype, NativeConstruct::RegExp);
        register_wrapper_prototype(heap, "RegExp", self.regexp_prototype);
        globals.insert(PropertyKey::intern(heap, "RegExp"), method_descriptor(regexp_fn_val));

        // `Promise`: the object lives in `vm::object::PromiseObject`, and the
        // methods that must *call* JS (`then`, `catch`) are dispatched by the
        // VM; the registration below is what makes the names resolvable.
        let promise_fn_val = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new("Promise", NativeEntry::Builtin(GlobalBuiltin::Promise), 1, "Promise"),
        )));
        promise::register_promise_prototype(&self.promise_prototype, heap);
        promise::register_promise_statics(&promise_fn_val, heap);
        // `Promise.prototype[Symbol.toStringTag] === "Promise"` (ES 27.2.5.5).
        define_string_tag(heap, &self.promise_prototype, "Promise");
        // `Promise[Symbol.species]` (ES 27.2.2.3) is an accessor returning its
        // receiver, mirroring `Map`/`Set`/`Array`; the VM answers the getter.
        let promise_species_getter = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new(promise::PROMISE_SPECIES_NATIVE, crate::vm::native::NativeEntry::VmSpecial(crate::vm::native::SpecialOp::Species), 0, "get [Symbol.species]"),
        )));
        if let Value::Object(promise_obj) = &promise_fn_val {
            let _ = promise_obj.borrow_mut().define_property(heap, species_symbol_key(),
                PropertyDescriptor {
                    value: Value::Undefined,
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    getter: Some(promise_species_getter),
                    setter: None,
                },
            );
        }
        Self::link_constructor_prototype(heap, &promise_fn_val, &self.promise_prototype, NativeConstruct::Promise);
        register_wrapper_prototype(heap, "Promise", self.promise_prototype);
        globals.insert(PropertyKey::intern(heap, "Promise"), method_descriptor(promise_fn_val));
        globals.insert(PropertyKey::intern(heap, "JSON"), method_descriptor(json::register_json(heap)));

        // Global convenience functions (they are plain functions, not
        // constructors, so they have no `prototype` slot).
        for (name, builtin, length) in [
            ("isNaN", GlobalBuiltin::IsNaN, 1),
            ("isFinite", GlobalBuiltin::IsFinite, 1),
            // parseInt / parseFloat 已与 Number 静态属性共享同一函数对象（上方）。
            // URI handling (ES 19.2.6): everyday scripts encode query strings
            // and paths, and the engine had no way to do either.
            ("encodeURI", GlobalBuiltin::EncodeURI, 1),
            ("encodeURIComponent", GlobalBuiltin::EncodeURIComponent, 1),
            ("decodeURI", GlobalBuiltin::DecodeURI, 1),
            ("decodeURIComponent", GlobalBuiltin::DecodeURIComponent, 1),
        ] {
            globals.insert(
                PropertyKey::intern(heap, name),
                method_descriptor(Value::Object(heap.alloc(Object::NativeFunction(
                    NativeFunctionObject::new(name, NativeEntry::Builtin(builtin), length, name.to_string()),
                )))),
            );
        }

        // ES 19.1.1–19.1.3: `undefined` / `NaN` / `Infinity` are properties of the
        // global object with `{writable: false, enumerable: false, configurable:
        // false}`. The lowering reads them as literals, so registering them only
        // makes their *property* semantics observable:
        // `Object.getOwnPropertyDescriptor(globalThis, 'undefined')` has a value,
        // `Object.getOwnPropertyNames(globalThis)` lists them (but `Object.keys`
        // does not), and `undefined = 5` is a silent no-op / strict TypeError
        // instead of creating a writable global of that name.
        globals.insert(
            PropertyKey::intern(heap, "undefined"),
            constant_descriptor(Value::Undefined),
        );
        globals.insert(
            PropertyKey::intern(heap, "NaN"),
            constant_descriptor(Value::Number(f64::NAN)),
        );
        globals.insert(
            PropertyKey::intern(heap, "Infinity"),
            constant_descriptor(Value::Number(f64::INFINITY)),
        );

        // Prototype registry for `Object(value)` / ToObject boxing, and for the
        // array objects the engine creates outside the `New` prologue.
        register_wrapper_prototype(heap, "Array", self.array_prototype);
        register_wrapper_prototype(heap, "Object", self.object_prototype);
        register_wrapper_prototype(heap, "Boolean", self.boolean_prototype);
        register_wrapper_prototype(heap, "Number", self.number_prototype);
        register_wrapper_prototype(heap, "String", self.string_prototype);
        register_wrapper_prototype(heap, "Symbol", self.symbol_prototype);
        register_wrapper_prototype(heap, "ArrayBuffer", self.arraybuffer_prototype);
        register_wrapper_prototype(heap, "DataView", self.dataview_prototype);
        // Error prototypes: `Error(msg)` without `new` still needs the right
        // `[[Prototype]]` on the object it returns.
        register_wrapper_prototype(heap, "Error", self.error_prototype);
        register_wrapper_prototype(heap, "TypeError", self.type_error_prototype);
        register_wrapper_prototype(heap, "ReferenceError", self.reference_error_prototype);
        register_wrapper_prototype(heap, "RangeError", self.range_error_prototype);
        register_wrapper_prototype(heap, "SyntaxError", self.syntax_error_prototype);
        register_wrapper_prototype(heap, "URIError", self.uri_error_prototype);
        register_wrapper_prototype(heap, "EvalError", self.eval_error_prototype);
    }
}

// ─────────────────────────────────────────────────────────
// Built-in property attributes (ES 17)
// ─────────────────────────────────────────────────────────

/// Attribute set of every built-in *method*: writable, non-enumerable,
/// configurable. Applies to prototype methods, static methods and `constructor`
/// back-references.


/// Attribute set of a built-in *constant* (`Math.PI`, `Number.MAX_VALUE`, …):
/// read-only, non-enumerable, non-configurable.
pub fn constant_descriptor(value: Value) -> PropertyDescriptor {
    PropertyDescriptor {
        value,
        writable: false,
        enumerable: false,
        configurable: false,
        getter: None,
        setter: None,
    }
}

/// Attribute set of a *built-in* `C.prototype`: read-only, non-enumerable,
/// non-configurable (ES 17). User functions' `F.prototype` is writable —
/// see `new_function_object`.
pub fn constructor_prototype_descriptor(value: Value) -> PropertyDescriptor {
    PropertyDescriptor {
        value,
        writable: false,
        enumerable: false,
        configurable: false,
        getter: None,
        setter: None,
    }
}

// ─────────────────────────────────────────────────────────
// Dispatchers
// ─────────────────────────────────────────────────────────

/// True when `err` only means "there is no built-in with that name", as opposed
/// to a genuine failure raised by a built-in that does exist.
///
/// Both come back as a `TypeError` from the name-keyed dispatch tables, so the
/// message is the only discriminator. Call sites that must not swallow real
/// errors use this predicate; see `VM`'s `CallMethod`.


// ─────────────────────────────────────────────────────────
// Internal dispatch helpers — Number
// ─────────────────────────────────────────────────────────

fn dispatch_to_string(heap: &mut Heap, obj: &Value) -> Result<Value, RuntimeError> {
    match obj {
        Value::Object(obj_ref) => {
            let (kind, class_name) = {
                let borrowed = obj_ref.borrow();
                (borrowed.kind(), borrowed.class_name())
            };
            match kind {
                ObjectKind::Array => {
                    if let Some(arr) = obj_ref
                        .borrow().as_array()
                    {
                        if arr.is_arguments() {
                            // `arguments` shares the ArrayObject representation
                            // but is not an Array (ES: Object.prototype.toString
                            // yields "[object Arguments]").
                            Ok(Value::string("[object Arguments]"))
                        } else {
                            Ok(Value::string(&arr.join_elements()))
                        }
                    } else {
                        Ok(Value::string(&format!("[object {class_name}]")))
                    }
                }
                ObjectKind::Boolean => {
                    // Boolean wrapper — unwrap
                    if let Some(inner) = obj_ref
                        .borrow().as_ordinary()
                    {
                        if let Some(v) = inner.property_get(&PropertyKey::well_known("__value__").expect("well-known name")) {
                            return Ok(Value::string(&v.value.to_js_string_primitive()));
                        }
                    }
                    Ok(Value::string(&obj.to_js_string_primitive()))
                }
                ObjectKind::Number | ObjectKind::String | ObjectKind::Symbol => {
                    // Primitive wrappers stringify to the wrapped primitive.
                    Ok(Value::string(&obj.to_js_string_primitive()))
                }
                // `new Error("x").toString()` is "Error: x": an error instance
                // stringifies through `Error.prototype.toString`, which by-name
                // dispatch cannot see (any ordinary object would otherwise fall
                // through to `[object <Class>]`).
                _ if class_name == "Error" => error::error_prototype_to_string(heap, obj),
                _ => Ok(Value::string(&format!("[object {class_name}]"))),
            }
        }
        Value::Bool(b) => Ok(Value::string(&b.to_string())),
        Value::Number(n) => Ok(Value::string(&number_to_string(*n))),
        Value::String(s) => Ok(Value::string(&s.to_string_lossy())),
        Value::Symbol(sym) => {
            let desc = match &sym.description {
                Some(d) => format!("Symbol({})", d),
                None => "Symbol()".to_string(),
            };
            Ok(Value::string(&desc))
        }
        _ => Ok(Value::string(&obj.to_js_string_primitive())),
    }
}

/// ES 7.1.12.1 `Number::toString(x, 10)`.
///
/// The shortest round-trip digits come from Rust's `{:e}` formatting; the
/// choice between fixed and exponential notation is the spec's own rule
/// (exponents below -6 or at/above 21 switch to `e` notation), which plain
/// `f64::to_string` does not follow: `String(1e21)` is `"1e+21"`, and
/// `String(0.0000001)` is `"1e-7"`.









// ─────────────────────────────────────────────────────────
// Prototype object backing
// ─────────────────────────────────────────────────────────

/// 内建原型对象就是**普通对象**：`class_name` 是默认的 `"Object"`，自有属性走
/// shape / `attrs` / 字典模式。
///
/// 它以前是一个独立变体（`Object::Proto`）外加一整套手写的 `impl JSObject` +
/// `impl Trace`，但与 `Ordinary` 的差别只有 `class_name` —— 而那恰好是
/// `OrdinaryObject` 的默认值，所以这里直接建普通对象。20 个变体因此收敛到 19 个，
/// 也少了一条"新增变体要记得手写 15 个方法"的路径。
/// Create a built-in prototype object.
///
/// Per ES, built-in prototypes are ordinary objects with no internal slots;
/// their `Object.prototype.toString` identity comes from `@@toStringTag`
/// where the spec defines one (Map, Set, Symbol, …). Prototypes that *are*
/// exotic instances (Array.prototype, Boolean/Number/String.prototype,
/// Function.prototype) are constructed directly by the caller instead.
fn new_proto(heap: &mut Heap, parent: Option<Gc<Object>>) -> Gc<Object> {
    let obj = crate::vm::object::OrdinaryObject::with_optional_prototype(parent);
    heap.alloc(Object::Ordinary(obj))
}

// ─────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────

/// 注册一个**自带实现**的静态方法（迁移目标形状）。
///
/// 与 [`set_static_method`] 的区别只有一个：实现是**真的**被存进函数对象的
/// （`NativeEntry`），调用点不会再按名字回查。名字继续保留，只用于
/// `Function.prototype.toString` 与 `length` / `name`。
pub(crate) fn set_static_method_impl(
    obj: &Value,
    name: &str,
    heap: &mut Heap,
    entry: crate::vm::native::NativeEntry,
    length: usize,
    display: &str,
) {
    let Value::Object(obj_ref) = obj else {
        return;
    };
    let owner = native_function_name(obj).unwrap_or_default();
    let full = if owner.is_empty() {
        name.to_string()
    } else {
        format!("{owner}.{name}")
    };
    let key = PropertyKey::intern(heap, name);
    let desc = method_descriptor(Value::Object(heap.alloc(Object::NativeFunction(
        crate::vm::object::NativeFunctionObject::new(&full, entry, length, display),
    ))));
    let _ = obj_ref.borrow_mut().define_property(heap, key, desc);
}

pub(crate) fn set_static_method_arity_impl(
    obj: &Value,
    name: &str,
    heap: &mut Heap,
    arity: usize,
    entry: crate::vm::native::NativeEntry,
    display: &str,
) {
    set_static_method_impl(obj, name, heap, entry, arity, display);
    let Value::Object(obj_ref) = obj else {
        return;
    };
    let key = PropertyKey::intern(heap, name);
    let method = obj_ref.borrow().property_get(&key).map(|d| d.value);
    if let Some(Value::Object(fn_ref)) = method {
        let _ = fn_ref.borrow_mut().define_property(
            heap,
            PropertyKey::well_known("length").expect("well-known name"),
            PropertyDescriptor::data_descriptor(Value::Number(arity as f64)),
        );
    }
}
/// Prefix used to name prototype methods in `NativeFunctionObject::name`.
///
/// The VM strips it and dispatches to `call_prototype_method`, passing the
/// receiver as the first argument.
/// Property used to mark a class constructor (calling it without `new` throws).
pub const PROTO_METHOD_PREFIX: &str = "__proto_method__";

/// Prefixes for the `Map.prototype` / `Set.prototype` methods the VM
/// implements (`has`, `delete`, `clear`, `forEach`, `entries`, …).
///
/// They cannot ride on [`PROTO_METHOD_PREFIX`] even though they answer to the
/// same names: `keys` / `values` / `entries` / `forEach` also live on
/// `Array.prototype`, and the receiver rules disagree —
/// `Array.prototype.keys.call(1)` yields an empty iterator while
/// `Map.prototype.keys.call(1)` is a TypeError. Nor can `Map` and `Set` *share*
/// a prefix: `Set.prototype.has` and `Map.prototype.has` are different methods
/// with the same name, and `Set.prototype.has.call(new Map())` has to be a
/// TypeError — decidable only if the dispatch name says which prototype the
/// method came from.
pub const MAP_METHOD_PREFIX: &str = "__map_method__";
pub const SET_METHOD_PREFIX: &str = "__set_method__";
/// Same idea for the two weak collections (ES 23.3.3 / 23.4.3). They have
/// fewer methods and no iterator, but `get`/`set`/`add`/`has`/`delete` are
/// still names that exist on other objects.
pub const WEAKMAP_METHOD_PREFIX: &str = "__weakmap_method__";
pub const WEAKSET_METHOD_PREFIX: &str = "__weakset_method__";

/// Install the `Symbol.toStringTag` of a collection prototype
/// (`Map.prototype[Symbol.toStringTag] === "Map"`, ES 23.1.3.14 & friends).
pub fn define_string_tag(heap: &mut Heap, proto: &Gc<Object>, tag: &str) {
    let _ = proto.borrow_mut().define_property(heap, to_string_tag_symbol_key(),
        PropertyDescriptor {
            value: Value::string(tag),
            writable: false,
            enumerable: false,
            configurable: true,
            getter: None,
            setter: None,
        },
    );
}
/// Declared arity (`length`) of a built-in, keyed by the name it is registered
/// under: `"Array"` (constructor), `"Object.keys"` (static), `"push"`
/// (prototype method, registered as `"__proto_method__push"`) or `"Math.atan"`.
///
/// Mirrors the ES clause headings, where optional parameters (brackets) and
/// rest parameters do *not* count towards `length`. `Number.prototype.toString`
/// is the only built-in whose `length` (1) differs from the same-named method
/// elsewhere (0), so it is registered explicitly by `register_number_prototype`.
///
/// Every entry is verified against test262's `**/length.js` tests by
/// `tests/features/builtin_metadata.rs`; a name missing from this table keeps
/// `length === 0`, which is what most predicates want anyway.

/// 注册一个**自带实现**的原型方法（迁移目标形状）。
///
/// 分派名保持 `__proto_method__<name>`（`length` / `name` 由它派生），但实现
/// 已经装在函数对象上，`call_prototype_method` 不再参与。
pub(crate) fn set_prototype_method_impl(
    proto: &Gc<Object>,
    heap: &mut Heap,
    name: &str,
    entry: crate::vm::native::NativeEntry,
    length: usize,
    display: &str,
) {
    let key = PropertyKey::intern(heap, name);
    let method_val = Value::Object(heap.alloc(Object::NativeFunction(
        crate::vm::object::NativeFunctionObject::new(&format!("{PROTO_METHOD_PREFIX}{name}"), entry, length, display),
    )));
    let _ = proto
        .borrow_mut()
        .define_property(heap, key, method_descriptor(method_val));
}

/// [`set_prototype_method_impl`] 的显式 arity 版本（`Number.prototype.toString.length`
/// 是 1，而同名的其它 `toString` 是 0，名字推不出来）。
pub(crate) fn set_prototype_method_arity_impl(
    proto: &Gc<Object>,
    heap: &mut Heap,
    name: &str,
    arity: usize,
    entry: crate::vm::native::NativeEntry,
    display: &str,
) {
    let key = PropertyKey::intern(heap, name);
    let mut method =
        crate::vm::object::NativeFunctionObject::new(&format!("{PROTO_METHOD_PREFIX}{name}"), entry, arity, display);
    method.set_length(arity);
    let value = method_descriptor(Value::Object(heap.alloc(Object::NativeFunction(method))));
    let _ = proto.borrow_mut().define_property(heap, key, value);
}
/// `thisNumberValue` (ES 20.1.3.x): a Number primitive or a Number **wrapper**,
/// nothing else. `Number.prototype.toString.call({})` / `.call('1')` are
/// TypeErrors, they do not coerce (that is `ToNumber`, which is a different
/// operation and needs user `valueOf` anyway).


/// `thisBooleanValue` — the Boolean twin of [`require_number`].
pub fn require_boolean(value: &Value) -> Result<bool, RuntimeError> {
    let incompatible = || {
        RuntimeError::TypeError(
            "Boolean.prototype method called on an incompatible receiver".to_string(),
        )
    };
    match value {
        Value::Bool(b) => Ok(*b),
        Value::Object(obj_ref) => {
            let borrowed = obj_ref.borrow();
            if let crate::vm::gc::Object::PrimitiveWrapper(wrapper) = &*borrowed
                && let Value::Bool(b) = wrapper.wrapped()
            {
                return Ok(*b);
            }
            Err(incompatible())
        }
        _ => Err(incompatible()),
    }
}


/// 是不是原生内建函数 —— **只判种类，不复制名字**（已有实现，调用路径上用它，
/// 免得为了问一句"是不是原生"去 `clone` 一个名字串）。


pub use object::{descriptor_to_value, object_keys, object_values};





impl crate::vm::native::CollectionOp {
    /// 纯集合方法由方法身份直接选实现；VM 侧不再按名字分派。
    pub(crate) fn call(
        self,
        heap: &mut crate::vm::gc::Heap,
        this: &Value,
        args: &[Value],
    ) -> Result<Value, RuntimeError> {
        use crate::vm::native::CollectionOp as C;
        match self {
            C::MapGet => map::map_get(this, args),
            C::MapHas => map::map_has(this, args),
            C::MapSet => map::map_set(this, args),
            C::MapDelete => map::map_delete(this, args),
            C::MapClear => map::map_clear(this, args),
            C::SetAdd => set::set_add(this, args),
            C::SetHas => set::set_has(this, args),
            C::SetDelete => set::set_delete(this, args),
            C::SetClear => set::set_clear(this, args),
            C::WeakMapSet => weak::weakmap_set(this, args),
            C::WeakMapGet => weak::weakmap_get(this, args),
            C::WeakMapHas => weak::weakmap_has(this, args),
            C::WeakMapDelete => weak::weakmap_delete(this, args),
            C::WeakSetAdd => weak::weakset_add(this, args),
            C::WeakSetHas => weak::weakset_has(this, args),
            C::WeakSetDelete => weak::weakset_delete(this, args),
            C::MapForEach
            | C::MapGetOrInsert
            | C::MapGetOrInsertComputed
            | C::SetForEach
            | C::SetUnion
            | C::SetIntersection
            | C::SetDifference
            | C::SetSymmetricDifference
            | C::SetIsSubsetOf
            | C::SetIsSupersetOf
            | C::SetIsDisjointFrom
            | C::WeakMapGetOrInsert
            | C::WeakMapGetOrInsertComputed => Err(RuntimeError::TypeError(format!(
                "{} must be handled by the VM",
                self.as_str()
            ))),
        }
    }

    pub(crate) fn is_pure(self) -> bool {
        use crate::vm::native::CollectionOp as C;
        matches!(
            self,
            C::MapGet
                | C::MapHas
                | C::MapSet
                | C::MapDelete
                | C::MapClear
                | C::SetAdd
                | C::SetHas
                | C::SetDelete
                | C::SetClear
                | C::WeakMapSet
                | C::WeakMapGet
                | C::WeakMapHas
                | C::WeakMapDelete
                | C::WeakSetAdd
                | C::WeakSetHas
                | C::WeakSetDelete
        )
    }
}
