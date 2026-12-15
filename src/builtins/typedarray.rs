//! `ArrayBuffer` and the TypedArray views over it (ES 23.2 / 25.1).
//!
//! The bytes live in `ArrayBufferObject`; a view is `TypedArrayObject`, whose
//! `property_get("0")` decodes from the buffer. That aliasing is the whole point
//! of the feature (`new Uint8Array(buf)` and `buf` see each other's writes), and
//! it is why the element type lives in the VM rather than in a `Vec<Value>`.

use crate::RuntimeError;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::native::SpecialOp;
use crate::vm::object::{NativeFunctionObject, TypedArrayKind};
use crate::vm::property::{PropertyDescriptor, PropertyKey};

use crate::vm::value::Value;

pub use crate::vm::exotic::typedarray::*;

pub fn register_arraybuffer_prototype(proto: &Gc<Object>, heap: &mut Heap) {
    // 同 TypedArray 的 `subarray` / `slice`：这个闭包**永不被调用**，
    // `ArrayBuffer.prototype.slice` 实际由 `call_prototype_method` 按名字分派到
    // `ab_slice`（它需要 `heap`，而闭包签名拿不到）。
    super::set_prototype_method_impl(proto, heap, "slice", crate::vm::native::NativeEntry::Vm(crate::builtins::dispatch::legacy_proto_entry("slice").expect("legacy proto op")), 2, "slice");
    let desc = accessor(heap, AB_BYTE_LENGTH_NATIVE, SpecialOp::AbByteLength);
    let _ = proto.borrow_mut().define_property(
        heap,
        PropertyKey::well_known("byteLength").expect("well-known name"),
        desc,
    );
}

/// `DataView.prototype`: the 8 `get*` / 8 `set*` methods and the three accessors
/// (`buffer` / `byteLength` / `byteOffset`).
pub fn register_dataview_prototype(proto: &Gc<Object>, heap: &mut Heap) {
    let get_types: [(DataViewType, &str, usize); 8] = [
        (DataViewType::Int8, "getInt8", 1),
        (DataViewType::Uint8, "getUint8", 1),
        (DataViewType::Int16, "getInt16", 1),
        (DataViewType::Uint16, "getUint16", 1),
        (DataViewType::Int32, "getInt32", 1),
        (DataViewType::Uint32, "getUint32", 1),
        (DataViewType::Float32, "getFloat32", 1),
        (DataViewType::Float64, "getFloat64", 1),
    ];
    for (_ty, name, length) in get_types {
        super::set_prototype_method_impl(
            proto,
            heap,
            name,
            crate::vm::native::NativeEntry::VmDataView(crate::vm::native::DataViewOp::Get(_ty)),
        length, name);
    }
    let set_types: [(DataViewType, &str, usize); 8] = [
        (DataViewType::Int8, "setInt8", 2),
        (DataViewType::Uint8, "setUint8", 2),
        (DataViewType::Int16, "setInt16", 2),
        (DataViewType::Uint16, "setUint16", 2),
        (DataViewType::Int32, "setInt32", 2),
        (DataViewType::Uint32, "setUint32", 2),
        (DataViewType::Float32, "setFloat32", 2),
        (DataViewType::Float64, "setFloat64", 2),
    ];
    for (_ty, name, length) in set_types {
        super::set_prototype_method_impl(
            proto,
            heap,
            name,
            crate::vm::native::NativeEntry::VmDataView(crate::vm::native::DataViewOp::Set(_ty)),
        length, name);
    }
    let desc = accessor(heap, DV_BUFFER_NATIVE, SpecialOp::DvBuffer);
    let _ = proto.borrow_mut().define_property(heap, PropertyKey::well_known("buffer").expect("well-known name"), desc);
    let desc = accessor(heap, DV_BYTE_LENGTH_NATIVE, SpecialOp::DvByteLength);
    let _ = proto.borrow_mut().define_property(heap, PropertyKey::well_known("byteLength").expect("well-known name"), desc);
    let desc = accessor(heap, DV_BYTE_OFFSET_NATIVE, SpecialOp::DvByteOffset);
    let _ = proto.borrow_mut().define_property(heap, PropertyKey::well_known("byteOffset").expect("well-known name"), desc);
    // ES 24.2.3.2：`DataView.prototype[Symbol.toStringTag] === "DataView"`。
    let _ = proto.borrow_mut().define_property(
        heap,
        crate::builtins::to_string_tag_symbol_key(),
        crate::vm::PropertyDescriptor {
            value: Value::string("DataView"),
            writable: false,
            enumerable: false,
            configurable: true,
            getter: None,
            setter: None,
        },
    );
}

pub fn register_arraybuffer_statics(ctor: &Value) {
    let _ = ctor;
}

/// `%TypedArray%.prototype` 的**共享**部分：方法族 + 四个取值器 + `Symbol.iterator`
/// （泛型工厂：视图是类数组的，迭代时读 `length` 再读下标）。
///
/// 只应在 `%TypedArray%.prototype` 上调用一次 —— 八个具体 prototype 经原型链继承
/// 即可。以前是八个 prototype 各注册一份（与基类重复），已去重；与类型有关的
/// 那一项见 [`register_typedarray_bytes_per_element`]。
pub fn register_typedarray_prototype(proto: &Gc<Object>, heap: &mut Heap) {
    use crate::vm::native::VmSlot;
    // ES 23.2.3.24：set(source, offset = 0)，length 是 1。
    super::set_prototype_method_arity_impl(
        proto,
        heap,
        "set",
        1,
        VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name("set").expect("typedarray proto op")).entry(),
    "set");
    // 下面这两个闭包**永不被调用**：`set_prototype_method` 只登记名字，实际分派
    // 在 `call_prototype_method` 里按名字走（`ta_subarray` / `ta_slice`）。留着
    // 只是为了满足签名，别被它误导成"subarray/slice 返回 undefined"。
    super::set_prototype_method_impl(proto, heap, "subarray", VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name("subarray").expect("typedarray proto op")).entry(), 0, "subarray");
    super::set_prototype_method_impl(proto, heap, "slice", VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name("slice").expect("typedarray proto op")).entry(), 2, "slice");
    super::set_prototype_method_impl(proto, heap, "fill", VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name("fill").expect("typedarray proto op")).entry(), 1, "fill");
    // 只读 / 原地的一族（不需要回调 ⇒ 不需要 VM）：
    super::set_prototype_method_impl(proto, heap, "indexOf", VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name("indexOf").expect("typedarray proto op")).entry(), 1, "indexOf");
    super::set_prototype_method_impl(proto, heap, "lastIndexOf", VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name("lastIndexOf").expect("typedarray proto op")).entry(), 1, "lastIndexOf");
    super::set_prototype_method_impl(proto, heap, "includes", VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name("includes").expect("typedarray proto op")).entry(), 1, "includes");
    super::set_prototype_method_impl(proto, heap, "join", VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name("join").expect("typedarray proto op")).entry(), 1, "join");
    super::set_prototype_method_impl(proto, heap, "reverse", VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name("reverse").expect("typedarray proto op")).entry(), 0, "reverse");
    super::set_prototype_method_impl(proto, heap, "at", VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name("at").expect("typedarray proto op")).entry(), 1, "at");
    super::set_prototype_method_impl(proto, heap, "copyWithin", VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name("copyWithin").expect("typedarray proto op")).entry(), 2, "copyWithin");

    // 回调一族（`map` / `filter` / …）：闭包**永不被调用**，实际由 VM 的
    // `try_typedarray_callback_method` 接手（它们要 invoke 回调，还得按 species
    // 建出同类视图，builtins 层拿不到 VM）。
    // `keys` / `values` / `entries`：各带一个 slot，brand/detached check 在
    // `VM::typed_array_iterator_host` 里，不再由按名分派口猜接收者。
    for (name, length, slot) in [
        ("keys", 0, VmSlot::TypedArrayKeys),
        ("values", 0, VmSlot::TypedArrayValues),
        ("entries", 0, VmSlot::TypedArrayEntries),
    ] {
        super::set_prototype_method_impl(proto, heap, name, slot.entry(), length, name);
    }
    // ES2023 的一族：同样由 VM 分派 —— `findLast*` 要 invoke 谓词，`toSorted` 要
    // invoke 比较器，`with` / `toReversed` / `toSorted` 还要按 species 建新视图。
    for (m, length) in [
        ("with", 2),
        ("toReversed", 0),
        ("toSorted", 0),
        ("findLast", 1),
        ("findLastIndex", 1),
        ("sort", 1),
        ("toString", 0),
        ("toLocaleString", 0),
    ] {
        super::set_prototype_method_impl(proto, heap, m, VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name(m).expect("typedarray proto op")).entry(), length, m);
    }
    // `get %TypedArray%.prototype[@@toStringTag]`（23.2.3.32）：返回接收者自己的
    // TypedArray 名，不是常量 —— 故必须是取值器而非数据属性。
    let desc = accessor(heap, TA_TO_STRING_TAG_NATIVE, SpecialOp::TaToStringTag);
    let _ = proto
        .borrow_mut()
        .define_property(heap, crate::builtins::to_string_tag_symbol_key(), desc);
    for (m, length) in [
        ("map", 1),
        ("filter", 1),
        ("forEach", 1),
        ("some", 1),
        ("every", 1),
        ("find", 1),
        ("findIndex", 1),
        ("reduce", 1),
        ("reduceRight", 1),
    ] {
        super::set_prototype_method_impl(proto, heap, m, VmSlot::TypedArrayProto(crate::vm::native::TypedArrayProtoOp::from_name(m).expect("typedarray proto op")).entry(), length, m);
    }

    let desc = accessor(heap, TA_LENGTH_NATIVE, SpecialOp::TaLength);
    let _ = proto.borrow_mut().define_property(heap, PropertyKey::well_known("length").expect("well-known name"), desc);
    let desc = accessor(heap, TA_BYTE_LENGTH_NATIVE, SpecialOp::TaByteLength);
    let _ = proto.borrow_mut().define_property(heap, PropertyKey::well_known("byteLength").expect("well-known name"), desc);
    let desc = accessor(heap, TA_BYTE_OFFSET_NATIVE, SpecialOp::TaByteOffset);
    let _ = proto.borrow_mut().define_property(heap, PropertyKey::well_known("byteOffset").expect("well-known name"), desc);
    let desc = accessor(heap, TA_BUFFER_NATIVE, SpecialOp::TaBuffer);
    let _ = proto.borrow_mut().define_property(heap, PropertyKey::well_known("buffer").expect("well-known name"), desc);
    // Iterating a view yields its elements: the factory reads `length` (a getter
    // here, which the VM dispatches) and then the indices.
    let desc = super::method_descriptor(Value::Object(heap.alloc(Object::NativeFunction(
        NativeFunctionObject::new(crate::vm::iterator::ITERATOR_NATIVE_NAME, crate::vm::native::NativeEntry::VmSpecial(
                crate::vm::native::SpecialOp::ArrayIteratorFactory,
            ), 0, "[Symbol.iterator]"),
    ))));
    let _ = proto
        .borrow_mut()
        .define_property(heap, crate::vm::iterator::iterator_symbol_key(), desc);
}

/// 具体 prototype 上唯一**与类型有关**的一项：`BYTES_PER_ELEMENT`（ES 23.2.5.3）。
///
/// 它是数据属性且不可配置，所以必须逐类型给值 —— 不能放到共享基类上
/// （`%TypedArray%.prototype` 上并没有这一项）。
pub fn register_typedarray_bytes_per_element(
    heap: &mut Heap,
    kind: TypedArrayKind,
    proto: &Gc<Object>,
) {
    let _ = proto.borrow_mut().define_property(
        heap,
        PropertyKey::well_known("BYTES_PER_ELEMENT").expect("well-known name"),
        data(Value::Number(kind.bytes_per_element() as f64)),
    );
}

/// A non-enumerable, non-configurable data property — the attributes
/// `BYTES_PER_ELEMENT` carries (ES 23.2.5.3).
fn data(value: Value) -> PropertyDescriptor {
    PropertyDescriptor {
        value,
        writable: false,
        enumerable: false,
        configurable: false,
        getter: None,
        setter: None,
    }
}

/// An accessor with only a getter, as every `length`-style property is.
fn accessor(
    heap: &mut Heap,
    getter_name: &str,
    op: crate::vm::native::SpecialOp,
) -> PropertyDescriptor {
    PropertyDescriptor {
        value: Value::Undefined,
        writable: true,
        enumerable: false,
        configurable: true,
        getter: Some(Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new(getter_name, crate::vm::native::NativeEntry::VmSpecial(op), 0, getter_name.to_string()),
        )))),
        setter: None,
    }
}

impl crate::vm::native::TypedArrayProtoOp {
    /// 由方法身份直接选实现，vm 侧不再经过 `call_prototype_method` 名字表。
    pub(crate) fn call(
        self,
        heap: &mut crate::vm::gc::Heap,
        this: &Value,
        args: &[Value],
    ) -> Result<Value, RuntimeError> {
        use crate::vm::native::TypedArrayProtoOp as Op;
        match self {
            Op::set => ta_set(heap, this, args),
            Op::subarray => ta_subarray(heap, this, args),
            Op::slice => ta_slice(heap, this, args),
            Op::fill => ta_fill(this, args),
            Op::indexOf => ta_index_of(this, args),
            Op::lastIndexOf => ta_last_index_of(this, args),
            Op::includes => ta_includes(this, args),
            Op::join | Op::toString | Op::toLocaleString => ta_join(this, args),
            Op::reverse => ta_reverse(this, args),
            Op::at => ta_at(this, args),
            Op::copyWithin => ta_copy_within(this, args),
            // 回调族由 VM 的宿主处理，不会走到纯实现兜底。
            Op::with
            | Op::toReversed
            | Op::toSorted
            | Op::findLast
            | Op::findLastIndex
            | Op::sort
            | Op::map
            | Op::filter
            | Op::forEach
            | Op::some
            | Op::every
            | Op::find
            | Op::findIndex
            | Op::reduce
            | Op::reduceRight => Err(RuntimeError::TypeError(format!(
                "%TypedArray%.prototype.{} must be handled by the VM",
                self.as_str()
            ))),
        }
    }
}
