//! 注册期直接绑定的内建函数入口（C2）。
//!
//! 这里只做签名适配：把只会用 `Heap` / `Value` 的纯内建函数包成
//! `NativeEntry::Vm` 需要的形状。运行期不再经过 `&str` 或名字枚举。

use crate::bytecode::Module;
use crate::vm::{RuntimeError, Value, VM};

type VmEntry = fn(&mut VM, &Value, &[Value], &Module) -> Result<Value, RuntimeError>;

pub(crate) fn object_has_own_property(
    vm: &mut VM,
    this: &Value,
    args: &[Value],
    _module: &Module,
) -> Result<Value, RuntimeError> {
    super::object::object_has_own_property(vm.heap_mut(), this, args)
}

pub(crate) fn object_is_prototype_of(
    _vm: &mut VM,
    this: &Value,
    args: &[Value],
    _module: &Module,
) -> Result<Value, RuntimeError> {
    super::object::object_is_prototype_of(this, args)
}

pub(crate) fn object_property_is_enumerable(
    vm: &mut VM,
    this: &Value,
    args: &[Value],
    _module: &Module,
) -> Result<Value, RuntimeError> {
    super::object::object_property_is_enumerable(vm.heap_mut(), this, args)
}

pub(crate) fn object_to_locale_string(
    vm: &mut VM,
    this: &Value,
    _args: &[Value],
    _module: &Module,
) -> Result<Value, RuntimeError> {
    crate::vm::convert::require_object_coercible(this)?;
    if let Value::Object(obj_ref) = this
        && obj_ref.borrow().kind() == crate::vm::ObjectKind::Array
    {
        return Ok(Value::string(&this.to_js_string_primitive()));
    }
    super::dispatch_to_string(vm.heap_mut(), this)
}

pub(crate) fn regexp_test(
    _vm: &mut VM,
    this: &Value,
    args: &[Value],
    _module: &Module,
) -> Result<Value, RuntimeError> {
    super::regexp::regexp_test(this, args)
}

pub(crate) fn regexp_exec(
    vm: &mut VM,
    this: &Value,
    args: &[Value],
    _module: &Module,
) -> Result<Value, RuntimeError> {
    super::regexp::regexp_exec(vm.heap_mut(), this, args)
}

pub(crate) fn regexp_to_string(
    _vm: &mut VM,
    this: &Value,
    _args: &[Value],
    _module: &Module,
) -> Result<Value, RuntimeError> {
    super::regexp::regexp_to_string(this)
}

pub(crate) fn symbol_to_string(
    _vm: &mut VM,
    this: &Value,
    _args: &[Value],
    _module: &Module,
) -> Result<Value, RuntimeError> {
    // Symbol.prototype.toString 的 thisSymbolValue 先解包 PrimitiveWrapper
    // （`Object.assign(Symbol(), …)` 的结果就是包装对象）。
    let primitive = super::symbol::symbol_to_primitive(this)?;
    super::symbol::symbol_to_string(&primitive)
}

pub(crate) fn arraybuffer_slice(
    vm: &mut VM,
    this: &Value,
    args: &[Value],
    _module: &Module,
) -> Result<Value, RuntimeError> {
    super::typedarray::ab_slice(vm.heap_mut(), this, args)
}

macro_rules! dataview_wrapper {
    ($name:ident, $ty:path, $body:ident) => {
        pub(crate) fn $name(
            _vm: &mut VM,
            this: &Value,
            args: &[Value],
            _module: &Module,
        ) -> Result<Value, RuntimeError> {
            super::typedarray::$body(this, args, $ty)
        }
    };
}

dataview_wrapper!(dv_get_int8, super::typedarray::DataViewType::Int8, dv_get);
dataview_wrapper!(dv_get_uint8, super::typedarray::DataViewType::Uint8, dv_get);
dataview_wrapper!(dv_get_int16, super::typedarray::DataViewType::Int16, dv_get);
dataview_wrapper!(dv_get_uint16, super::typedarray::DataViewType::Uint16, dv_get);
dataview_wrapper!(dv_get_int32, super::typedarray::DataViewType::Int32, dv_get);
dataview_wrapper!(dv_get_uint32, super::typedarray::DataViewType::Uint32, dv_get);
dataview_wrapper!(dv_get_float32, super::typedarray::DataViewType::Float32, dv_get);
dataview_wrapper!(dv_get_float64, super::typedarray::DataViewType::Float64, dv_get);
dataview_wrapper!(dv_set_int8, super::typedarray::DataViewType::Int8, dv_set);
dataview_wrapper!(dv_set_uint8, super::typedarray::DataViewType::Uint8, dv_set);
dataview_wrapper!(dv_set_int16, super::typedarray::DataViewType::Int16, dv_set);
dataview_wrapper!(dv_set_uint16, super::typedarray::DataViewType::Uint16, dv_set);
dataview_wrapper!(dv_set_int32, super::typedarray::DataViewType::Int32, dv_set);
dataview_wrapper!(dv_set_uint32, super::typedarray::DataViewType::Uint32, dv_set);
dataview_wrapper!(dv_set_float32, super::typedarray::DataViewType::Float32, dv_set);
dataview_wrapper!(dv_set_float64, super::typedarray::DataViewType::Float64, dv_set);

macro_rules! reflect_wrapper {
    ($name:ident, $body:path) => {
        pub(crate) fn $name(
            vm: &mut VM,
            _this: &Value,
            args: &[Value],
            _module: &Module,
        ) -> Result<Value, RuntimeError> {
            $body(vm.heap_mut(), args)
        }
    };
}

reflect_wrapper!(reflect_has, super::reflect::reflect_has);
reflect_wrapper!(reflect_delete_property, super::reflect::reflect_delete_property);
reflect_wrapper!(reflect_own_keys, super::reflect::reflect_own_keys);
reflect_wrapper!(
    reflect_get_own_property_descriptor,
    super::reflect::reflect_get_own_property_descriptor
);
reflect_wrapper!(reflect_get_prototype_of, super::reflect::reflect_get_prototype_of);
reflect_wrapper!(reflect_set_prototype_of, super::reflect::reflect_set_prototype_of);
reflect_wrapper!(reflect_is_extensible, super::reflect::reflect_is_extensible);
reflect_wrapper!(reflect_prevent_extensions, super::reflect::reflect_prevent_extensions);

/// 注册期用：把名字映射到直接函数指针，运行期不再查表。
pub(crate) fn reflect_entry(name: &str) -> Option<VmEntry> {
    Some(match name {
        "has" => reflect_has,
        "deleteProperty" => reflect_delete_property,
        "ownKeys" => reflect_own_keys,
        "getOwnPropertyDescriptor" => reflect_get_own_property_descriptor,
        "getPrototypeOf" => reflect_get_prototype_of,
        "setPrototypeOf" => reflect_set_prototype_of,
        "isExtensible" => reflect_is_extensible,
        "preventExtensions" => reflect_prevent_extensions,
        _ => return None,
    })
}

pub(crate) fn legacy_proto_entry(name: &str) -> Option<VmEntry> {
    Some(match name {
        "hasOwnProperty" => object_has_own_property,
        "isPrototypeOf" => object_is_prototype_of,
        "propertyIsEnumerable" => object_property_is_enumerable,
        "toLocaleString" => object_to_locale_string,
        "test" => regexp_test,
        "exec" => regexp_exec,
        "toString" => regexp_to_string,
        "slice" => arraybuffer_slice,
        "getInt8" => dv_get_int8,
        "getUint8" => dv_get_uint8,
        "getInt16" => dv_get_int16,
        "getUint16" => dv_get_uint16,
        "getInt32" => dv_get_int32,
        "getUint32" => dv_get_uint32,
        "getFloat32" => dv_get_float32,
        "getFloat64" => dv_get_float64,
        "setInt8" => dv_set_int8,
        "setUint8" => dv_set_uint8,
        "setInt16" => dv_set_int16,
        "setUint16" => dv_set_uint16,
        "setInt32" => dv_set_int32,
        "setUint32" => dv_set_uint32,
        "setFloat32" => dv_set_float32,
        "setFloat64" => dv_set_float64,
        _ => return None,
    })
}

fn vm_only_static(_heap: &mut crate::vm::gc::Heap, _args: &[Value]) -> Result<Value, RuntimeError> {
    Err(RuntimeError::TypeError(
        "this static method must be handled by the VM".to_string(),
    ))
}

/// 注册期把纯静态方法名钉成函数指针；运行期不再查名字表。
pub(crate) fn static_pure_entry(
    name: &'static str,
) -> Option<crate::vm::native::PureStatic> {
    Some(match name {
        "Object.getOwnPropertyDescriptor" => super::object::object_get_own_property_descriptor,
        "Object.hasOwn" => super::object::object_has_own,
        "Object.defineProperty" => super::object::object_define_property,
        "Object.defineProperties" => super::object::object_define_properties,
        "Object.create" => super::object::object_create,
        "Object.getOwnPropertyNames" => super::object::object_get_own_property_names,
        "Object.getOwnPropertySymbols" => super::object::object_get_own_property_symbols,
        "Object.getPrototypeOf" => super::object::object_get_prototype_of,
        "Object.setPrototypeOf" => |_h, a| super::object::object_set_prototype_of(a),
        "Object.isExtensible" => |_h, a| super::object::object_is_extensible(a),
        "Object.preventExtensions" => |_h, a| super::object::object_prevent_extensions(a),
        "Reflect.has" => super::reflect::reflect_has,
        "Reflect.deleteProperty" => super::reflect::reflect_delete_property,
        "Reflect.getOwnPropertyDescriptor" => super::reflect::reflect_get_own_property_descriptor,
        "Reflect.getPrototypeOf" => super::reflect::reflect_get_prototype_of,
        "Reflect.setPrototypeOf" => super::reflect::reflect_set_prototype_of,
        "Reflect.isExtensible" => super::reflect::reflect_is_extensible,
        "Reflect.preventExtensions" => super::reflect::reflect_prevent_extensions,
        "Reflect.ownKeys" => super::reflect::reflect_own_keys,
        "Reflect.defineProperty" | "Reflect.get" | "Reflect.set" | "Reflect.apply"
        | "Reflect.construct" => vm_only_static,
        _ => return None,
    })
}
