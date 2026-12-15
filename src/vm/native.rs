//! 原生内建的**实现载体**：函数对象自带行为，不再靠名字回查。
//!
//! 以前 `NativeFunctionObject` 只存一个 `name: String`，实现散在四张按名字
//! `match` 的表里（`call_native_by_name` / `call_native` / `call_static_method` /
//! `call_prototype_method`），每次调用都要重新解析一遍名字，还要派生 arity 表、
//! 前缀约定、`name` 显示串推导等一整套「字符串 → 事实」的解码器。
//!
//! 现在改成：**注册时**就把实现放进 [`NativeEntry`]，调用点只做一次间接调用。
//!
//! 分派的键必须是**函数对象身份**，不能是接收者的类型：`Array.prototype.slice`
//! 可以被取出并挂到任意对象上调用（`Array.prototype.slice.call("abc")`），
//! 规范里它与 `String.prototype.slice` 是两个不同的函数对象。接收者的种类只用于
//! `thisNumberValue` 一类的 brand check，该检查在实现内部，不在分派口。
//!
//! 两种实现都在用：[`NativeEntry::Heap`] 是不跑用户代码的纯算子，
//! [`NativeEntry::Vm`] 用于要回调 JS / 造迭代器 / 入 promise job 队列的方法。
//! 后者的函数指针由 [`VmSlot::entry`] 在**注册期**解析，`builtins/` 只登记
//! 一个纯数据符号，不认识 `VM` 类型。

use crate::bytecode::Module;
use crate::vm::gc::Heap;
use crate::vm::{PromiseState, RuntimeError, VM, Value};

/// 只碰堆的实现：不跑用户代码，也就不需要 `VM` / `Module`。
///
/// 第一个参数是 `this`（静态方法与构造器忽略它），第二个是实参。绝大多数
/// `builtins/*` 里的实现已经是这个形状，或只差一个非捕获闭包适配
/// （`|heap, _this, args| object_keys(heap, args)`）。
pub(crate) type HeapImpl = fn(&mut Heap, &Value, &[Value]) -> Result<Value, RuntimeError>;

/// 需要 VM 的实现：要回调 JS、造迭代器 / promise、驱动迭代协议等。
///
/// `builtins/` 不直接引用 VM：它登记的是 [`VmSlot`] 这个**纯数据符号**，
/// `VmSlot::entry()` 在这里把符号解析成函数指针。于是「slot → 实现」只有
/// 一处、编译期穷尽，而且解析发生在**注册期**，调用期只有一次间接调用。
pub(crate) type VmImpl = fn(&mut VM, &Value, &[Value], &Module) -> Result<Value, RuntimeError>;

/// 不经由 VM 的全局内建函数，按**身份**分派，不再靠名字字符串查表。
///
/// 这是 `call_native` 名字表的类型化替代品：每个函数对象在注册时钉住一个
/// 变体，调用期只做一次穷举 match。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GlobalBuiltin {
    Object,
    Array,
    Boolean,
    Function,
    Symbol,
    Date,
    RegExp,
    Promise,
    Map,
    Set,
    WeakMap,
    WeakSet,
    ParseInt,
    ParseFloat,
    EncodeURI,
    EncodeURIComponent,
    DecodeURI,
    DecodeURIComponent,
    IsNaN,
    IsFinite,
}

impl GlobalBuiltin {
    fn call(
        self,
        vm: &mut VM,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // B1：需要 ToString / ToNumber 的全局函数必须通过 RuntimeOps 转换，
        // 否则带自定义 `toString` / `valueOf` 的对象会被静默当作
        // `"[object Object]"` / `NaN`。纯构造分支只用 `heap`，借用互不重叠。
        match self {
            Self::Object => crate::vm::convert::object_constructor(&mut vm.heap, args),
            Self::Array => crate::vm::convert::array_constructor(&mut vm.heap, args),
            Self::Boolean => crate::vm::convert::boolean_constructor(args),
            Self::Function => crate::vm::convert::function_constructor(&mut vm.heap, args),
            Self::Symbol => {
                // ES 19.4.1.1 ToString(description) 可以重入脚本；对象参数必须
                // 经 RuntimeOps 的标准 ToPrimitive("string") 而不是在这里猜。
                let description = match args.first() {
                    Some(value) if !matches!(value, Value::Undefined) => {
                        let mut ops = crate::vm::runtime_ops::RuntimeOps::new(vm, module);
                        Some(ops.to_string(value)?)
                    }
                    _ => None,
                };
                crate::vm::symbols::symbol_constructor_from_description(description)
            }
            Self::Date => crate::vm::exotic::date::date_as_function(&mut vm.heap, args),
            Self::RegExp => {
                crate::vm::exotic::regexp::regexp_construct_value(&mut vm.heap, args, None)
            }
            Self::Promise => Err(RuntimeError::TypeError(
                "Constructor Promise requires 'new'".to_string(),
            )),
            Self::Map => Err(RuntimeError::TypeError(
                "Constructor Map requires 'new'".to_string(),
            )),
            Self::Set => Err(RuntimeError::TypeError(
                "Constructor Set requires 'new'".to_string(),
            )),
            Self::WeakMap | Self::WeakSet => Err(RuntimeError::TypeError(
                "Constructor requires 'new'".to_string(),
            )),
            Self::ParseInt => {
                let mut ops = crate::vm::runtime_ops::RuntimeOps::new(vm, module);
                let text = match args.first() {
                    Some(v) => ops.to_string(v)?,
                    None => return Ok(Value::Number(f64::NAN)),
                };
                let radix = match args.get(1) {
                    Some(v) => {
                        let number = ops.to_number(v)?;
                        crate::vm::convert::to_uint32(number) as i32
                    }
                    None => 0,
                };
                crate::vm::algorithms::global::global_parse_int(&text, radix)
            }
            Self::ParseFloat => {
                let mut ops = crate::vm::runtime_ops::RuntimeOps::new(vm, module);
                let text = match args.first() {
                    Some(v) => ops.to_string(v)?,
                    None => return Ok(Value::Number(f64::NAN)),
                };
                crate::vm::algorithms::global::global_parse_float(&text)
            }
            Self::EncodeURI | Self::EncodeURIComponent => {
                let whole_uri = self == Self::EncodeURI;
                let owned = match args.first() {
                    Some(Value::String(_)) => None,
                    other => Some({
                        let mut ops = crate::vm::runtime_ops::RuntimeOps::new(vm, module);
                        match other {
                            Some(v) => ops.to_string_wtf8(v)?,
                            None => crate::vm::wtf8::Wtf8Buf::from_str("undefined"),
                        }
                    }),
                };
                let text = match (args.first(), &owned) {
                    (Some(Value::String(s)), _) => &**s,
                    (_, Some(buf)) => buf,
                    _ => unreachable!(),
                };
                crate::vm::algorithms::global::global_encode_uri(&mut vm.heap, text, whole_uri)
            }
            Self::DecodeURI | Self::DecodeURIComponent => {
                let whole_uri = self == Self::DecodeURI;
                let owned = match args.first() {
                    Some(Value::String(_)) => None,
                    other => Some({
                        let mut ops = crate::vm::runtime_ops::RuntimeOps::new(vm, module);
                        match other {
                            Some(v) => ops.to_string_wtf8(v)?,
                            None => crate::vm::wtf8::Wtf8Buf::from_str("undefined"),
                        }
                    }),
                };
                let text = match (args.first(), &owned) {
                    (Some(Value::String(s)), _) => &**s,
                    (_, Some(buf)) => buf,
                    _ => unreachable!(),
                };
                crate::vm::algorithms::global::global_decode_uri(&mut vm.heap, text, whole_uri)
            }
            Self::IsNaN => {
                let mut ops = crate::vm::runtime_ops::RuntimeOps::new(vm, module);
                let n = match args.first() {
                    Some(v) => ops.to_number(v)?,
                    None => f64::NAN,
                };
                Ok(Value::Bool(n.is_nan()))
            }
            Self::IsFinite => {
                let mut ops = crate::vm::runtime_ops::RuntimeOps::new(vm, module);
                let n = match args.first() {
                    Some(v) => ops.to_number(v)?,
                    None => return Ok(Value::Bool(false)),
                };
                Ok(Value::Bool(n.is_finite()))
            }
        }
    }
}

/// `%TypedArray%.prototype` 方法身份，取代按名字查表。
#[derive(Clone, Copy, Debug)]
#[allow(non_camel_case_types)]
pub(crate) enum TypedArrayProtoOp {
    set,
    subarray,
    slice,
    fill,
    indexOf,
    lastIndexOf,
    includes,
    join,
    reverse,
    at,
    copyWithin,
    with,
    toReversed,
    toSorted,
    findLast,
    findLastIndex,
    sort,
    toString,
    toLocaleString,
    map,
    filter,
    forEach,
    some,
    every,
    find,
    findIndex,
    reduce,
    reduceRight,
}

impl TypedArrayProtoOp {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::set => "set",
            Self::subarray => "subarray",
            Self::slice => "slice",
            Self::fill => "fill",
            Self::indexOf => "indexOf",
            Self::lastIndexOf => "lastIndexOf",
            Self::includes => "includes",
            Self::join => "join",
            Self::reverse => "reverse",
            Self::at => "at",
            Self::copyWithin => "copyWithin",
            Self::with => "with",
            Self::toReversed => "toReversed",
            Self::toSorted => "toSorted",
            Self::findLast => "findLast",
            Self::findLastIndex => "findLastIndex",
            Self::sort => "sort",
            Self::toString => "toString",
            Self::toLocaleString => "toLocaleString",
            Self::map => "map",
            Self::filter => "filter",
            Self::forEach => "forEach",
            Self::some => "some",
            Self::every => "every",
            Self::find => "find",
            Self::findIndex => "findIndex",
            Self::reduce => "reduce",
            Self::reduceRight => "reduceRight",
        }
    }
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "set" => Self::set,
            "subarray" => Self::subarray,
            "slice" => Self::slice,
            "fill" => Self::fill,
            "indexOf" => Self::indexOf,
            "lastIndexOf" => Self::lastIndexOf,
            "includes" => Self::includes,
            "join" => Self::join,
            "reverse" => Self::reverse,
            "at" => Self::at,
            "copyWithin" => Self::copyWithin,
            "with" => Self::with,
            "toReversed" => Self::toReversed,
            "toSorted" => Self::toSorted,
            "findLast" => Self::findLast,
            "findLastIndex" => Self::findLastIndex,
            "sort" => Self::sort,
            "toString" => Self::toString,
            "toLocaleString" => Self::toLocaleString,
            "map" => Self::map,
            "filter" => Self::filter,
            "forEach" => Self::forEach,
            "some" => Self::some,
            "every" => Self::every,
            "find" => Self::find,
            "findIndex" => Self::findIndex,
            "reduce" => Self::reduce,
            "reduceRight" => Self::reduceRight,
            _ => return None,
        })
    }

}

/// 一个原生内建的实现。
#[derive(Clone, Copy, Debug)]
pub(crate) enum NativeEntry {
    /// 纯静态方法：注册期固定名字、策略与实现指针。
    ObjectStatic(&'static ObjectStaticData),
    /// 纯算法实现（见 [`HeapImpl`]）。
    Heap(HeapImpl),
    /// 全局内建函数：身份由 `GlobalBuiltin` 固定。
    Builtin(GlobalBuiltin),
    /// 需要 VM 的实现（见 [`VmImpl`]）。
    Vm(VmImpl),
    /// `Array.prototype` 方法：算法由 `ArrayOp` 选中（注册期钉在函数对象上）。
    VmArray(ArrayOp),
    /// `String.prototype` 方法：算法由 `StringOp` 选中。
    VmString(StringOp),
    /// 无状态的特殊内建（getter / species / Function.prototype 工具等）。
    VmSpecial(SpecialOp),
    /// Map/Set/WeakMap/WeakSet 原型方法：归属由 op 决定。
    VmCollection(CollectionOp),
    /// TypedArray 原型方法：方法名在注册期钉在函数对象上。
    VmTypedArray(TypedArrayProtoOp),
    /// Error 构造器：种类在注册期钉在函数对象上。
    ErrorCtor(crate::vm::convert::ErrorType),
    /// 捕获状态的内建（`__bound__<id>` / `__revoke__<id>` 等的替代）。
    State(NativeState),
    /// `Date` 原型方法 / 静态方法：实参转换会跑用户 `valueOf` / `toString`，
    /// 因此必须由 VM 驱动（`RuntimeOps`），转换完再进纯算法。
    VmDate(DateOp),
    /// `DataView.prototype.get*/set*`（ES 24.2.1.1/2）：byteOffset / value 的
    /// ToNumber 可观察且顺序固定（转换 → detached → 越界），必须由 VM 驱动。
    VmDataView(DataViewOp),
}

/// `DataView` 的 get / set 方法族。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DataViewOp {
    Get(crate::vm::exotic::typedarray::DataViewType),
    Set(crate::vm::exotic::typedarray::DataViewType),
}

/// `Date` 的每个需要可重入转换的入口（ES 21.4）。
///
/// 分量类 setter 用 `SetParts { start, count, utc }` 表达"从哪个分量起覆盖
/// 多少项"；`SetFullYear` 与 `SetOneComponent`（`setMonth` / `setDate`）的
/// 分量组合方式不同，单独成立。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DateOp {
    SetTime,
    SetFullYear,
    /// `start` / `count` 都是分量表下标（≤ 6），用 `u8` 保证 `NativeEntry`
    /// 不因这个变体变大（`Object` 有 256 B 硬预算）。
    SetParts { start: u8, count: u8, utc: bool },
    SetOneComponent { which: u8 },
    Parse,
    Utc,
    Now,
}

/// 内建构造器的身份。`None` 表示没有 `[[Construct]]`，其余变体取代
/// `native_construct` 里按名字字符串的 switch。
#[derive(Clone, Copy, Debug)]
pub(crate) enum NativeConstruct {
    None,
    Bound(u32),
    Object,
    Array,
    Boolean,
    Number,
    String,
    Function,
    /// `Symbol` 有 [[Construct]]（所以 IsConstructor(Symbol) 为真），但其内部
    /// 方法无条件抛 TypeError；与 `None`（根本没有 [[Construct]]）不同。
    Symbol,
    Error(crate::vm::convert::ErrorType),
    Map,
    Set,
    WeakMap,
    WeakSet,
    ArrayBuffer,
    DataView,
    TypedArray(crate::vm::object::TypedArrayKind),
    Date,
    RegExp,
    Promise,
    Proxy,
}

/// 内建函数对象携带的完整 spec（调用、构造、length、display_name）。
#[derive(Clone, Debug)]
pub(crate) struct NativeSpec {
    pub(crate) call: NativeEntry,
    pub(crate) construct: NativeConstruct,
    /// 规范的 `Function.length`，创建时就固定在 spec 上。
    pub(crate) length: usize,
    /// 可观察的 `Function.name`。
    pub(crate) display_name: String,
}

impl NativeSpec {
    pub(crate) fn new(call: NativeEntry, length: usize, display_name: String) -> Self {
        Self {
            call,
            construct: NativeConstruct::None,
            length,
            display_name,
        }
    }
}

/// 只能 `new` 的构造器被直接调用时的统一错误实现。
pub(crate) fn requires_new(
    _vm: &mut VM,
    _this: &Value,
    _args: &[Value],
    _module: &Module,
) -> Result<Value, RuntimeError> {
    Err(RuntimeError::TypeError(
        "Constructor requires 'new'".to_string(),
    ))
}

/// GeneratorValidate: the receiver must actually carry the `[[GeneratorState]]`
/// internal slot (a Proxy or ordinary object does not).
fn generator_receiver_id(this: &Value) -> Result<u64, RuntimeError> {
    let Value::Object(obj_ref) = this else {
        return Err(RuntimeError::TypeError(
            "Generator.prototype method called on a non-object".to_string(),
        ));
    };
    let borrowed = obj_ref.borrow();
    let Some(generator) = borrowed.as_generator() else {
        return Err(RuntimeError::TypeError(
            "Generator.prototype method called on an incompatible receiver".to_string(),
        ));
    };
    Ok(generator.id)
}

/// 函数对象携带的状态：id 不再是名字的一部分，调用时无需解析字符串。
#[derive(Clone, Copy, Debug)]
pub(crate) enum NativeState {
    Bound(u32),
    Revoke(u32),
    GeneratorPrototypeNext,
    GeneratorPrototypeReturn,
    GeneratorPrototypeThrow,
    IteratorPrototypeNext(crate::vm::iterator::IteratorPrototypeKind),
    PromiseResolve(u64),
    PromiseReject(u64),
    /// Resolving functions created by `PromiseResolveThenableJob`: a fresh
    /// pair with its own `AlreadyResolved` record (`resolution`).
    PromiseResolveJob { promise: u64, resolution: u64 },
    PromiseRejectJob { promise: u64, resolution: u64 },
    PromiseAggregate {
        id: u64,
        index: usize,
        fulfilled: bool,
    },
    PromiseCapability(u64),
    PromiseFinally {
        id: u64,
        on_rejected: bool,
    },
    RegExpGetter(RegExpProp),
}

/// `RegExp.prototype` 的只读取值器身份，取代名字字符串。
#[derive(Clone, Copy, Debug)]
pub(crate) enum RegExpProp {
    Source,
    Flags,
    Global,
    IgnoreCase,
    Multiline,
    Sticky,
    Unicode,
    DotAll,
}

impl RegExpProp {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Flags => "flags",
            Self::Global => "global",
            Self::IgnoreCase => "ignoreCase",
            Self::Multiline => "multiline",
            Self::Sticky => "sticky",
            Self::Unicode => "unicode",
            Self::DotAll => "dotAll",
        }
    }
}

impl NativeEntry {
    /// 调用这个内建。调用点只有这一处判断「是哪个实现」。
    pub(crate) fn call(
        self,
        vm: &mut VM,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        match self {
            NativeEntry::Heap(f) => f(&mut vm.heap, this, args),
            NativeEntry::Builtin(b) => b.call(vm, args, module),
            NativeEntry::Vm(f) => f(vm, this, args, module),
            NativeEntry::VmArray(op) => vm.array_proto_host(op, this, args, module),
            NativeEntry::VmString(op) => vm.string_proto_host(op, this, args, module),
            NativeEntry::VmSpecial(op) => vm.special_host(op, this, args, module),
            NativeEntry::VmDate(op) => vm.date_proto_host(op, this, args, module),
            NativeEntry::VmDataView(op) => vm.data_view_host(op, this, args, module),
            NativeEntry::VmCollection(op) => vm.collection_host(op, this, args, module),
            NativeEntry::ObjectStatic(data) => {
                vm.object_static_vm(data.name, data.pure, data.coerce, data.desc, args, module)
            }
            NativeEntry::VmTypedArray(op) => vm.typed_array_proto_host(op, this, args, module),
            NativeEntry::ErrorCtor(kind) => vm.error_ctor_host(kind, args, module),
            NativeEntry::State(state) => vm.call_state(state, this, args, module),
        }
    }
}

/// 纯静态实现函数指针：注册期由 builtins 填入，vm 侧只调用。
pub(crate) type PureStatic = fn(&mut Heap, &[Value]) -> Result<Value, RuntimeError>;

/// 纯静态方法的注册期数据。只以 `&'static` 指针形式放进枚举，避免把
/// `NativeEntry` / `Object` 撑大（Object 有 256 B 硬预算）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ObjectStaticData {
    pub(crate) name: &'static str,
    pub(crate) coerce: bool,
    pub(crate) desc: DescKind,
    pub(crate) pure: PureStatic,
}

/// builtins 侧登记的 VM 内建符号（不含任何 `VM` 类型，保持分层）。
#[derive(Clone, Copy, Debug)]
pub(crate) enum VmSlot {
    /// 纯静态方法：名字、策略与实现指针都在注册期固定。
    ObjectStatic(&'static ObjectStaticData),
    PromiseResolve,
    PromiseReject,
    PromiseAll,
    PromiseRace,
    PromiseAllSettled,
    PromiseAny,
    PromiseThen,
    PromiseCatch,
    PromiseFinally,
    ObjectAssign,
    ArrayIsArray,
    ArrayFrom,
    ArrayOf,
    StringFromCharCode,
    StringFromCodePoint,
    ObjectGetOwnPropertyDescriptor,
    ObjectHasOwn,
    ObjectDefineProperty,
    ObjectDefineProperties,
    ObjectCreate,
    ReflectHas,
    ReflectDeleteProperty,
    ReflectGetOwnPropertyDescriptor,
    ReflectDefineProperty,
    StringRaw,
    JsonStringify,
    JsonParse,
    TypedArrayFrom,
    TypedArrayOf,
    MapGroupBy,
    DetachArrayBufferHost,
    ObjectKeys,
    ObjectGetOwnPropertyNames,
    ObjectGetOwnPropertySymbols,
    ObjectGetPrototypeOf,
    ObjectSetPrototypeOf,
    ObjectIsExtensible,
    ObjectPreventExtensions,
    ProxyRevocable,
    ReflectGet,
    ReflectSet,
    ReflectApply,
    ReflectConstruct,
    ReflectOwnKeys,
    ReflectGetPrototypeOf,
    ReflectSetPrototypeOf,
    ReflectIsExtensible,
    ReflectPreventExtensions,
    ArrayEntries,
    ArrayKeys,
    ArrayValues,
    TypedArrayEntries,
    TypedArrayKeys,
    TypedArrayValues,
    MapEntries,
    MapKeys,
    MapValues,
    SetEntries,
    SetKeys,
    SetValues,
    ArrayProto(ArrayOp),
    StringProto(StringOp),
    Special(SpecialOp),
    Collection(CollectionOp),
    TypedArrayProto(TypedArrayProtoOp),
    MatchAll,
    ErrorToString,
    ForInKeys,
    ObjectLiteralProto,
    ObjectProtoToLocaleString,
    ErrorCtor(crate::vm::convert::ErrorType),
    ObjectProtoValueOf,
    SymbolProtoValueOf,
    SymbolFor,
    NumberCtor,
    FunctionToString,
    ObjectSeal,
    ObjectFreeze,
    NumberToFixed,
    NumberToExponential,
    NumberToPrecision,
    NumberToString,
    ObjectValues,
    ObjectEntries,
    ObjectGetOwnPropertyDescriptors,
    ObjectIsSealed,
    ObjectIsFrozen,
}

/// Map/Set/WeakMap/WeakSet 原型方法。方法归属由枚举变体固定，调用期不再从
/// `__map_method__<name>` 这类前缀里还原。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CollectionOp {
    MapGet,
    MapHas,
    MapSet,
    MapDelete,
    MapClear,
    MapForEach,
    MapGetOrInsert,
    MapGetOrInsertComputed,
    SetAdd,
    SetHas,
    SetDelete,
    SetClear,
    SetForEach,
    SetUnion,
    SetIntersection,
    SetDifference,
    SetSymmetricDifference,
    SetIsSubsetOf,
    SetIsSupersetOf,
    SetIsDisjointFrom,
    WeakMapSet,
    WeakMapGet,
    WeakMapHas,
    WeakMapDelete,
    WeakMapGetOrInsert,
    WeakMapGetOrInsertComputed,
    WeakSetAdd,
    WeakSetHas,
    WeakSetDelete,
}

impl CollectionOp {
    pub(crate) fn as_str(self) -> &'static str {
        use CollectionOp as C;
        match self {
            C::MapGet => "get",
            C::MapHas => "has",
            C::MapSet => "set",
            C::MapDelete => "delete",
            C::MapClear => "clear",
            C::MapForEach => "forEach",
            C::MapGetOrInsert => "getOrInsert",
            C::MapGetOrInsertComputed => "getOrInsertComputed",
            C::SetAdd => "add",
            C::SetHas => "has",
            C::SetDelete => "delete",
            C::SetClear => "clear",
            C::SetForEach => "forEach",
            C::SetUnion => "union",
            C::SetIntersection => "intersection",
            C::SetDifference => "difference",
            C::SetSymmetricDifference => "symmetricDifference",
            C::SetIsSubsetOf => "isSubsetOf",
            C::SetIsSupersetOf => "isSupersetOf",
            C::SetIsDisjointFrom => "isDisjointFrom",
            C::WeakMapSet => "set",
            C::WeakMapGet => "get",
            C::WeakMapHas => "has",
            C::WeakMapDelete => "delete",
            C::WeakMapGetOrInsert => "getOrInsert",
            C::WeakMapGetOrInsertComputed => "getOrInsertComputed",
            C::WeakSetAdd => "add",
            C::WeakSetHas => "has",
            C::WeakSetDelete => "delete",
        }
    }
}

/// `Array.prototype` 上需要 VM 实现的算法选择器。
///
/// 以前这些方法是靠 `method: &str` + 两张名单在多个分派口挑出来的；现在身份
/// 由函数对象携带，进入唯一实现后由这个穷尽枚举选择算法，编译期保证不漏。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArrayOp {
    Map,
    Filter,
    ForEach,
    Some,
    Every,
    Reduce,
    ReduceRight,
    Find,
    FindIndex,
    FlatMap,
    Sort,
    IndexOf,
    LastIndexOf,
    FindLast,
    FindLastIndex,
    ToReversed,
    ToSorted,
    ToSpliced,
    With,
    CopyWithin,
    Flat,
    Push,
    Pop,
    Shift,
    Unshift,
    Fill,
    ToLocaleString,
    // 读族：也走同一个 host（`try_array_read_method` / builtin 兜底）。
    Join,
    Slice,
    Includes,
    At,
    Concat,
    Reverse,
    Splice,
    ToString,
}

impl ArrayOp {
    pub(crate) const ALL: &'static [(&'static str, Self)] = &[
        ("map", Self::Map),
        ("filter", Self::Filter),
        ("forEach", Self::ForEach),
        ("some", Self::Some),
        ("every", Self::Every),
        ("reduce", Self::Reduce),
        ("reduceRight", Self::ReduceRight),
        ("find", Self::Find),
        ("findIndex", Self::FindIndex),
        ("flatMap", Self::FlatMap),
        ("sort", Self::Sort),
        ("indexOf", Self::IndexOf),
        ("lastIndexOf", Self::LastIndexOf),
        ("findLast", Self::FindLast),
        ("findLastIndex", Self::FindLastIndex),
        ("toReversed", Self::ToReversed),
        ("toSorted", Self::ToSorted),
        ("toSpliced", Self::ToSpliced),
        ("with", Self::With),
        ("copyWithin", Self::CopyWithin),
        ("flat", Self::Flat),
        ("push", Self::Push),
        ("pop", Self::Pop),
        ("shift", Self::Shift),
        ("unshift", Self::Unshift),
        ("fill", Self::Fill),
        ("toLocaleString", Self::ToLocaleString),
        ("join", Self::Join),
        ("slice", Self::Slice),
        ("includes", Self::Includes),
        ("at", Self::At),
        ("concat", Self::Concat),
        ("reverse", Self::Reverse),
        ("splice", Self::Splice),
        ("toString", Self::ToString),
    ];

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, op)| *op)
    }

    pub(crate) fn as_str(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(_, op)| *op == self)
            .map(|(n, _)| *n)
            .expect("ArrayOp is in ALL")
    }

    /// 会 `ArraySpeciesCreate` 的方法：`len > 2**32-1` 要 RangeError。
    pub(crate) fn uses_species(self) -> bool {
        matches!(
            self,
            Self::Map
                | Self::Filter
                | Self::FlatMap
                | Self::Flat
                | Self::ToReversed
                | Self::ToSorted
                | Self::ToSpliced
                | Self::With
        )
    }

    /// 无回调则必须抛 TypeError 的方法（其它方法允许省略回调）。
    pub(crate) fn needs_callback(self) -> bool {
        matches!(
            self,
            Self::Map
                | Self::Filter
                | Self::ForEach
                | Self::Some
                | Self::Every
                | Self::Reduce
                | Self::ReduceRight
                | Self::Find
                | Self::FindIndex
                | Self::FindLast
                | Self::FindLastIndex
                | Self::FlatMap
        )
    }
}

/// 不带捕获状态的特殊内建：getter、species、`Function.prototype` 工具等。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpecialOp {
    FunctionProto,
    FunctionHasInstance,
    ObjectToString,
    ObjectProtoGet,
    ObjectProtoSet,
    ThrowTypeError,
    SymbolDescription,
    /// `Date.prototype[Symbol.toPrimitive]`（ES 21.4.4.46）：hint "default" 与
    /// "string" 都走 toString（Date 是少数 default 优先字符串的类型）。
    DateToPrimitive,
    MapSize,
    SetSize,
    TaLength,
    TaByteLength,
    TaByteOffset,
    TaBuffer,
    AbByteLength,
    DvBuffer,
    DvByteLength,
    DvByteOffset,
    /// `%Array.prototype.values%` / TypedArray's `Symbol.iterator`: generic
    /// array-like iterator factory.
    ArrayIteratorFactory,
    /// `String.prototype[Symbol.iterator]`: ToString(this) then a code-point
    /// string iterator.
    StringIteratorFactory,
    /// `%IteratorPrototype%[Symbol.iterator]`: returns the receiver itself.
    IteratorIdentity,
    TaToStringTag,
    StringCtor,
    ProxyCtor,
    Species,
    RegExpMatch,
    RegExpReplace,
    RegExpSearch,
    RegExpSplit,
    FunctionCall,
    FunctionApply,
    FunctionBind,
    ObjectDefineGetter,
    ObjectDefineSetter,
    ObjectLookupGetter,
    ObjectLookupSetter,
}

/// `String.prototype` 上需要 VM 参与的方法（ToString(this) 与参数 ToPrimitive
/// 都可能跑用户代码，协议方法还要调用 `@@match` / `@@replace` 等）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StringOp {
    ValueOf,
    ToString,
    CharAt,
    CharCodeAt,
    Concat,
    Includes,
    IndexOf,
    Slice,
    Substring,
    ToUpperCase,
    ToLowerCase,
    Trim,
    Split,
    Match,
    MatchAll,
    Search,
    Replace,
    ReplaceAll,
    StartsWith,
    EndsWith,
    Repeat,
    TrimStart,
    TrimEnd,
    CodePointAt,
    At,
    Normalize,
    ToLocaleLowerCase,
    ToLocaleUpperCase,
    LocaleCompare,
    PadStart,
    PadEnd,
    LastIndexOf,
}

impl StringOp {
    pub(crate) const ALL: &'static [(&'static str, Self)] = &[
        ("valueOf", Self::ValueOf),
        ("toString", Self::ToString),
        ("charAt", Self::CharAt),
        ("charCodeAt", Self::CharCodeAt),
        ("concat", Self::Concat),
        ("includes", Self::Includes),
        ("indexOf", Self::IndexOf),
        ("slice", Self::Slice),
        ("substring", Self::Substring),
        ("toUpperCase", Self::ToUpperCase),
        ("toLowerCase", Self::ToLowerCase),
        ("trim", Self::Trim),
        ("split", Self::Split),
        ("match", Self::Match),
        ("matchAll", Self::MatchAll),
        ("search", Self::Search),
        ("replace", Self::Replace),
        ("replaceAll", Self::ReplaceAll),
        ("startsWith", Self::StartsWith),
        ("endsWith", Self::EndsWith),
        ("repeat", Self::Repeat),
        ("trimStart", Self::TrimStart),
        ("trimEnd", Self::TrimEnd),
        ("codePointAt", Self::CodePointAt),
        ("at", Self::At),
        ("normalize", Self::Normalize),
        ("toLocaleLowerCase", Self::ToLocaleLowerCase),
        ("toLocaleUpperCase", Self::ToLocaleUpperCase),
        ("localeCompare", Self::LocaleCompare),
        ("padStart", Self::PadStart),
        ("padEnd", Self::PadEnd),
        ("lastIndexOf", Self::LastIndexOf),
    ];

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(n, _)| *n == name).map(|(_, op)| *op)
    }

    pub(crate) fn as_str(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(_, op)| *op == self)
            .map(|(n, _)| *n)
            .expect("StringOp is in ALL")
    }

    /// 除 `matchAll`（单独走 `try_match_all_method`）外的协议方法。
    pub(crate) fn protocol_op(self) -> Option<StringProtocolOp> {
        Some(match self {
            Self::Match => StringProtocolOp::Match,
            Self::Search => StringProtocolOp::Search,
            Self::Split => StringProtocolOp::Split,
            Self::Replace => StringProtocolOp::Replace,
            Self::ReplaceAll => StringProtocolOp::ReplaceAll,
            _ => return None,
        })
    }
}

/// `String.prototype` 里走 `@@match` / `@@replace` / `@@search` / `@@split`
/// 协议的五个方法。注册期由 `StringOp` 决定，调用期不再解析字符串。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StringProtocolOp {
    Match,
    Search,
    Split,
    Replace,
    ReplaceAll,
}

/// `Object.*` / `Reflect.*` 静态方法里「描述符参数要跑用户代码」的那几种。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DescKind {
    None,
    /// 第三个参数是属性描述符，`[[Get]]` 字段要走 VM。
    DefineProperty,
    /// 第二个参数是「名字 → 描述符」的对象。
    DefineProperties,
    /// `Object.create` 的第二个参数同 `DefineProperties`。
    Create,
}

fn missing_pure(_heap: &mut Heap, _args: &[Value]) -> Result<Value, RuntimeError> {
    Err(RuntimeError::TypeError("pure static implementation missing".to_string()))
}

impl VmSlot {
    /// 解析成真正实现（注册期调用一次）；每个闭包都不捕获，coerce 成 `fn` 指针。
    pub(crate) fn entry(self) -> NativeEntry {
        // `Array.prototype` 一族直接带算法选择器，函数指针由 `NativeEntry::call`
        // 统一分发到 `VM::array_proto_host`，不用为每个方法生成一个闭包。
        if let VmSlot::ArrayProto(op) = self {
            return NativeEntry::VmArray(op);
        }
        if let VmSlot::StringProto(op) = self {
            return NativeEntry::VmString(op);
        }
        if let VmSlot::Special(op) = self {
            return NativeEntry::VmSpecial(op);
        }
        if let VmSlot::Collection(op) = self {
            return NativeEntry::VmCollection(op);
        }
        if let VmSlot::TypedArrayProto(name) = self {
            return NativeEntry::VmTypedArray(name);
        }
        if matches!(self, VmSlot::MatchAll) {
            return NativeEntry::Vm(|vm, this, args, module| {
                vm.try_match_all_method(this, args, module)
            });
        }
        if matches!(self, VmSlot::ErrorToString) {
            return NativeEntry::Vm(|vm, this, _args, module| {
                vm.error_to_string_host(this, module)
            });
        }
        if matches!(self, VmSlot::ForInKeys) {
            return NativeEntry::Vm(|vm, _this, args, _module| vm.for_in_keys(args));
        }
        if matches!(self, VmSlot::ObjectLiteralProto) {
            return NativeEntry::Vm(|vm, _this, args, _module| {
                vm.object_literal_proto(args)
            });
        }
        if let VmSlot::ErrorCtor(kind) = self {
            return NativeEntry::ErrorCtor(kind);
        }
        if matches!(self, VmSlot::ObjectProtoValueOf) {
            return NativeEntry::Vm(|vm, this, _args, _module| {
                // Object.prototype.valueOf does ToObject(this) and returns that
                // object itself — primitives become wrappers.
                crate::vm::convert::to_object(&mut vm.heap, this)
            });
        }
        if matches!(self, VmSlot::SymbolProtoValueOf) {
            return NativeEntry::Vm(|_vm, this, _args, _module| {
                crate::vm::symbols::symbol_to_primitive(this)
            });
        }
        if matches!(self, VmSlot::SymbolFor) {
            return NativeEntry::Vm(|vm, _this, args, module| {
                let key_value = args.first().cloned().unwrap_or(Value::Undefined);
                // ES 19.4.2.2 `Symbol.for(key)`：ToString(key) 可抛，且是
                // 可重入调用；注册表查插仍由纯 VM 函数完成。
                let key = {
                    let mut ops = crate::vm::runtime_ops::RuntimeOps::new(vm, module);
                    ops.to_string(&key_value)?
                };
                Ok(crate::vm::symbols::symbol_for_key(&key))
            });
        }
        if matches!(self, VmSlot::NumberCtor) {
            return NativeEntry::Vm(|vm, _this, args, module| vm.number_call(args, module));
        }
        if matches!(self, VmSlot::FunctionToString) {
            return NativeEntry::Vm(|vm, this, _args, _module| vm.function_to_string_host(this));
        }
        if matches!(self, VmSlot::NumberToFixed) {
            return NativeEntry::Vm(|vm, this, args, module| {
                vm.number_format_host("toFixed", this, args, module)
            });
        }
        if matches!(self, VmSlot::NumberToExponential) {
            return NativeEntry::Vm(|vm, this, args, module| {
                vm.number_format_host("toExponential", this, args, module)
            });
        }
        if matches!(self, VmSlot::NumberToPrecision) {
            return NativeEntry::Vm(|vm, this, args, module| {
                vm.number_format_host("toPrecision", this, args, module)
            });
        }
        if matches!(self, VmSlot::NumberToString) {
            return NativeEntry::Vm(|vm, this, args, module| {
                vm.number_to_string_host(this, args, module)
            });
        }
        if matches!(self, VmSlot::ObjectValues) {
            return NativeEntry::Vm(|vm, _this, args, module| {
                vm.object_enumerate_host("values", args, module)
            });
        }
        if matches!(self, VmSlot::ObjectEntries) {
            return NativeEntry::Vm(|vm, _this, args, module| {
                vm.object_enumerate_host("entries", args, module)
            });
        }
        if matches!(self, VmSlot::ObjectGetOwnPropertyDescriptors) {
            return NativeEntry::Vm(|vm, _this, args, module| {
                vm.object_descriptor_query("getOwnPropertyDescriptors", args, module)
            });
        }
        if matches!(self, VmSlot::ObjectIsSealed) {
            return NativeEntry::Vm(|vm, _this, args, module| {
                vm.object_descriptor_query("isSealed", args, module)
            });
        }
        if matches!(self, VmSlot::ObjectIsFrozen) {
            return NativeEntry::Vm(|vm, _this, args, module| {
                vm.object_descriptor_query("isFrozen", args, module)
            });
        }
        if matches!(self, VmSlot::ObjectSeal) {
            return NativeEntry::Vm(|vm, _this, args, module| {
                vm.object_integrity_vm(args, false, module)
            });
        }
        if matches!(self, VmSlot::ObjectFreeze) {
            return NativeEntry::Vm(|vm, _this, args, module| {
                vm.object_integrity_vm(args, true, module)
            });
        }
        let f: VmImpl = match self {
            VmSlot::PromiseResolve => |vm, this, args, module| {
                crate::vm::VM::promise_static_resolve(vm, this, args, module)
            },
            VmSlot::PromiseReject => |vm, this, args, module| {
                crate::vm::VM::promise_static_reject(vm, this, args, module)
            },
            VmSlot::PromiseAll => |vm, this, args, module| {
                crate::vm::VM::promise_static_all(vm, this, args, module)
            },
            VmSlot::PromiseRace => |vm, this, args, module| {
                crate::vm::VM::promise_static_race(vm, this, args, module)
            },
            VmSlot::PromiseAllSettled => |vm, this, args, module| {
                crate::vm::VM::promise_static_all_settled(vm, this, args, module)
            },
            VmSlot::PromiseAny => |vm, this, args, module| {
                crate::vm::VM::promise_static_any(vm, this, args, module)
            },
            VmSlot::PromiseThen => |vm, this, args, module| {
                crate::vm::VM::promise_proto_then(vm, this, args, module)
            },
            VmSlot::PromiseCatch => |vm, this, args, module| {
                crate::vm::VM::promise_proto_catch(vm, this, args, module)
            },
            VmSlot::PromiseFinally => |vm, this, args, module| {
                crate::vm::VM::promise_proto_finally(vm, this, args, module)
            },
            VmSlot::ObjectAssign => |vm, _this, args, module| vm.object_assign(args, module),
            VmSlot::ArrayIsArray => |vm, _this, args, module| {
                let value = args.first().cloned().unwrap_or(Value::Undefined);
                Ok(Value::Bool(vm.is_array_including_proxies(&value, module)?))
            },
            VmSlot::ArrayFrom => |vm, this, args, module| {
                let source = args.first().cloned().unwrap_or(Value::Undefined);
                let mapfn = args.get(1).cloned().unwrap_or(Value::Undefined);
                let this_arg = args.get(2).cloned().unwrap_or(Value::Undefined);
                vm.array_from(this, &source, &mapfn, &this_arg, module)
            },
            VmSlot::ArrayOf => |vm, this, args, module| vm.array_of(this, args, module),
            VmSlot::StringFromCharCode => |vm, _this, args, module| {
                vm.string_from_char_code_vm(args, module)
            },
            VmSlot::StringFromCodePoint => |vm, _this, args, module| {
                vm.string_from_code_point_vm(args, module)
            },
            VmSlot::ObjectStatic(data) => return NativeEntry::ObjectStatic(data),
            VmSlot::ObjectGetOwnPropertyDescriptor => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Object.getOwnPropertyDescriptor", missing_pure, true,
                    DescKind::None,
                    args,
                    module,
                )
            },
            VmSlot::ObjectHasOwn => |vm, _this, args, module| {
                vm.object_static_vm("Object.hasOwn", missing_pure, true, DescKind::None, args, module)
            },
            VmSlot::ObjectDefineProperty => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Object.defineProperty", missing_pure, true,
                    DescKind::DefineProperty,
                    args,
                    module,
                )
            },
            VmSlot::ObjectDefineProperties => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Object.defineProperties", missing_pure, false,
                    DescKind::DefineProperties,
                    args,
                    module,
                )
            },
            VmSlot::ObjectCreate => |vm, _this, args, module| {
                vm.object_static_vm("Object.create", missing_pure, false, DescKind::Create, args, module)
            },
            VmSlot::ReflectHas => |vm, _this, args, module| {
                vm.object_static_vm("Reflect.has", missing_pure, true, DescKind::None, args, module)
            },
            VmSlot::ReflectDeleteProperty => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Reflect.deleteProperty", missing_pure, true,
                    DescKind::None,
                    args,
                    module,
                )
            },
            VmSlot::ReflectGetOwnPropertyDescriptor => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Reflect.getOwnPropertyDescriptor", missing_pure, true,
                    DescKind::None,
                    args,
                    module,
                )
            },
            VmSlot::ReflectDefineProperty => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Reflect.defineProperty", missing_pure, true,
                    DescKind::DefineProperty,
                    args,
                    module,
                )
            },
            VmSlot::StringRaw => |vm, _this, args, module| vm.string_raw(args, module),
            VmSlot::JsonStringify => |vm, _this, args, module| {
                vm.json_stringify_full(args, module)
            },
            VmSlot::JsonParse => |vm, _this, args, module| vm.json_parse_full(args, module),
            VmSlot::TypedArrayFrom => |vm, this, args, module| {
                let source = args.first().cloned().unwrap_or(Value::Undefined);
                let mapfn = args.get(1).cloned().unwrap_or(Value::Undefined);
                let this_arg = args.get(2).cloned().unwrap_or(Value::Undefined);
                vm.typed_array_from(this, &source, &mapfn, &this_arg, module)
            },
            VmSlot::TypedArrayOf => |vm, this, args, module| {
                vm.typed_array_of(this, args, module)
            },
            VmSlot::MapGroupBy => |vm, _this, args, module| {
                let items = args.first().cloned().unwrap_or(Value::Undefined);
                let callback = args.get(1).cloned().unwrap_or(Value::Undefined);
                vm.map_group_by(&items, &callback, module)
            },
            VmSlot::DetachArrayBufferHost => |vm, _this, args, _module| {
                vm.detach_array_buffer_host(args)
            },
            // 下面七个只需要 Proxy trap + 纯 builtin 表，共用 `object_static_vm`
            // 的 `DescKind::None` 路径。
            VmSlot::ObjectKeys => |vm, _this, args, module| {
                vm.object_enumerate_host("keys", args, module)
            },
            VmSlot::ObjectGetOwnPropertyNames => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Object.getOwnPropertyNames", missing_pure, false,
                    DescKind::None,
                    args,
                    module,
                )
            },
            VmSlot::ObjectGetOwnPropertySymbols => |vm, _this, args, module| {
                // ES 19.1.2.7：非对象参数直接得到空数组，不做 ToObject。
                if matches!(
                    args.first(),
                    None | Some(crate::vm::Value::Undefined | crate::vm::Value::Null)
                ) {
                    return vm.object_static_vm(
                        "Object.getOwnPropertySymbols", missing_pure, false,
                        DescKind::None,
                        args,
                        module,
                    );
                }
                if !matches!(args.first(), Some(crate::vm::Value::Object(_))) {
                    return Ok(crate::vm::Value::Object(vm.heap.alloc(
                        crate::vm::gc::Object::Array(
                            crate::vm::object::ArrayObject::from_vec(Vec::new()),
                        ),
                    )));
                }
                vm.object_static_vm(
                    "Object.getOwnPropertySymbols", missing_pure, false,
                    DescKind::None,
                    args,
                    module,
                )
            },
            VmSlot::ObjectGetPrototypeOf => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Object.getPrototypeOf", missing_pure, false,
                    DescKind::None,
                    args,
                    module,
                )
            },
            VmSlot::ObjectSetPrototypeOf => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Object.setPrototypeOf", missing_pure, false,
                    DescKind::None,
                    args,
                    module,
                )
            },
            VmSlot::ObjectIsExtensible => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Object.isExtensible", missing_pure, false,
                    DescKind::None,
                    args,
                    module,
                )
            },
            VmSlot::ObjectPreventExtensions => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Object.preventExtensions", missing_pure, false,
                    DescKind::None,
                    args,
                    module,
                )
            },
            VmSlot::ProxyRevocable => |vm, _this, args, _module| vm.proxy_revocable_host(args),
            VmSlot::ReflectGet => |vm, _this, args, module| {
                vm.object_static_vm("Reflect.get", missing_pure, true, DescKind::None, args, module)
            },
            VmSlot::ReflectSet => |vm, _this, args, module| {
                vm.object_static_vm("Reflect.set", missing_pure, true, DescKind::None, args, module)
            },
            VmSlot::ReflectApply => |vm, _this, args, module| {
                vm.object_static_vm("Reflect.apply", missing_pure, false, DescKind::None, args, module)
            },
            VmSlot::ReflectConstruct => |vm, _this, args, module| {
                vm.object_static_vm("Reflect.construct", missing_pure, false, DescKind::None, args, module)
            },
            VmSlot::ReflectOwnKeys => |vm, _this, args, module| {
                vm.object_static_vm("Reflect.ownKeys", missing_pure, false, DescKind::None, args, module)
            },
            VmSlot::ReflectGetPrototypeOf => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Reflect.getPrototypeOf", missing_pure, false,
                    DescKind::None,
                    args,
                    module,
                )
            },
            VmSlot::ReflectSetPrototypeOf => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Reflect.setPrototypeOf", missing_pure, false,
                    DescKind::None,
                    args,
                    module,
                )
            },
            VmSlot::ReflectIsExtensible => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Reflect.isExtensible", missing_pure, false,
                    DescKind::None,
                    args,
                    module,
                )
            },
            VmSlot::ReflectPreventExtensions => |vm, _this, args, module| {
                vm.object_static_vm(
                    "Reflect.preventExtensions", missing_pure, false,
                    DescKind::None,
                    args,
                    module,
                )
            },
            // 三个同名的迭代器工厂靠函数身份区分：Array 的走 array iterator，
            // Map/Set/TypedArray 的同名方法将来各有自己的 slot。
            VmSlot::ArrayEntries => |vm, this, _args, module| {
                vm.array_iterator_host("entries", this, module)
            },
            VmSlot::ArrayKeys => |vm, this, _args, module| {
                vm.array_iterator_host("keys", this, module)
            },
            VmSlot::ArrayValues => |vm, this, _args, module| {
                vm.array_iterator_host("values", this, module)
            },
            VmSlot::TypedArrayEntries => |vm, this, _args, _module| {
                vm.typed_array_iterator_host("entries", this)
            },
            VmSlot::TypedArrayKeys => |vm, this, _args, _module| {
                vm.typed_array_iterator_host("keys", this)
            },
            VmSlot::TypedArrayValues => |vm, this, _args, _module| {
                vm.typed_array_iterator_host("values", this)
            },
            VmSlot::MapEntries => |vm, this, _args, module| vm.map_iterator(this, "entries", module),
            VmSlot::MapKeys => |vm, this, _args, module| vm.map_iterator(this, "keys", module),
            VmSlot::MapValues => |vm, this, _args, module| vm.map_iterator(this, "values", module),
            VmSlot::SetEntries => |vm, this, _args, module| vm.set_iterator(this, "entries", module),
            VmSlot::SetKeys => |vm, this, _args, module| vm.set_iterator(this, "keys", module),
            VmSlot::SetValues => |vm, this, _args, module| vm.set_iterator(this, "values", module),
            VmSlot::ArrayProto(_)
            | VmSlot::StringProto(_)
            | VmSlot::Special(_)
            | VmSlot::Collection(_)
            | VmSlot::TypedArrayProto(_)
            | VmSlot::MatchAll
            | VmSlot::ErrorToString
            | VmSlot::ForInKeys
            | VmSlot::ObjectLiteralProto
            | VmSlot::ErrorCtor(_)
            | VmSlot::ObjectProtoToLocaleString
            | VmSlot::ObjectProtoValueOf
            | VmSlot::SymbolProtoValueOf
            | VmSlot::SymbolFor
            | VmSlot::NumberCtor
            | VmSlot::FunctionToString
            | VmSlot::ObjectSeal
            | VmSlot::ObjectFreeze
            | VmSlot::NumberToFixed
            | VmSlot::NumberToExponential
            | VmSlot::NumberToPrecision
            | VmSlot::NumberToString
            | VmSlot::ObjectValues
            | VmSlot::ObjectEntries
            | VmSlot::ObjectGetOwnPropertyDescriptors
            | VmSlot::ObjectIsSealed
            | VmSlot::ObjectIsFrozen => unreachable!(),
        };
        NativeEntry::Vm(f)
    }
}

impl VM {
    /// 带状态内建的调用：`NativeState` 里已经装着 id，调用期不再 `strip_prefix`
    /// 加 `parse`（原来的 `__bound__<id>` / `__revoke__<id>` 全靠名字传状态）。
    pub(crate) fn call_state(
        &mut self,
        state: NativeState,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        match state {
            NativeState::Bound(id) => {
                let Some((target, this_arg, mut all)) = self
                    .bound_functions
                    .get(&id)
                    .map(|b| (b.target.clone(), b.this_arg.clone(), b.bound_args.clone()))
                else {
                    return Err(RuntimeError::InternalError(
                        "bound function is no longer available".to_string(),
                    ));
                };
                all.extend(args.iter().cloned());
                self.invoke(&target, this_arg, &all, module)
            }
            NativeState::Revoke(id) => {
                if let Some(Value::Object(obj_ref)) = self.revocable_proxies.get(&id) {
                    if let Some(proxy) = obj_ref.borrow_mut().as_proxy_mut() {
                        proxy.revoked = true;
                    }
                }
                Ok(Value::Undefined)
            }
            NativeState::GeneratorPrototypeNext => {
                let id = generator_receiver_id(this)?;
                let send = args.first().cloned().unwrap_or(Value::Undefined);
                self.generator_next(id, send, module)
            }
            NativeState::GeneratorPrototypeReturn => {
                let id = generator_receiver_id(this)?;
                let value = args.first().cloned().unwrap_or(Value::Undefined);
                self.generator_abrupt(id, Ok(value), module)
            }
            NativeState::GeneratorPrototypeThrow => {
                let id = generator_receiver_id(this)?;
                let reason = args.first().cloned().unwrap_or(Value::Undefined);
                self.generator_abrupt(id, Err(RuntimeError::Thrown(reason)), module)
            }
            NativeState::IteratorPrototypeNext(kind) => {
                let compatible = {
                    let Value::Object(obj_ref) = this else {
                        return Err(RuntimeError::TypeError(
                            "Iterator.prototype.next called on a non-object".to_string(),
                        ));
                    };
                    let borrowed = obj_ref.borrow();
                    let Some(iter) = borrowed.as_native_iterator() else {
                        return Err(RuntimeError::TypeError(
                            "Iterator.prototype.next called on an incompatible receiver"
                                .to_string(),
                        ));
                    };
                    iter.state()
                        .try_borrow()
                        .ok()
                        .and_then(|state| state.prototype_kind())
                        == Some(kind)
                };
                if !compatible {
                    return Err(RuntimeError::TypeError(
                        "Iterator.prototype.next called on an incompatible receiver".to_string(),
                    ));
                }
                let send = args.first().cloned();
                let (item, done) = self.iterator_next(this.clone(), send, module)?;
                Ok(Self::iterator_result(&mut self.heap, item, done))
            }
            NativeState::PromiseResolve(id) => {
                if let Some(promise) = self.state.promises.get(&id).cloned() {
                    let value = args.first().cloned().unwrap_or(Value::Undefined);
                    self.promise_resolve(&promise, value, module);
                }
                Ok(Value::Undefined)
            }
            NativeState::PromiseReject(id) => {
                if let Some(promise) = self.state.promises.get(&id).cloned() {
                    let value = args.first().cloned().unwrap_or(Value::Undefined);
                    self.promise_reject(&promise, value);
                }
                Ok(Value::Undefined)
            }
            NativeState::PromiseResolveJob { promise, resolution } => {
                if let Some(promise) = self.state.promises.get(&promise).cloned() {
                    let value = args.first().cloned().unwrap_or(Value::Undefined);
                    self.promise_resolve_job(&promise, value, resolution, module);
                }
                Ok(Value::Undefined)
            }
            NativeState::PromiseRejectJob { promise, resolution } => {
                if let Some(promise) = self.state.promises.get(&promise).cloned()
                    && self.claim_promise_job_resolution(resolution)
                {
                    let value = args.first().cloned().unwrap_or(Value::Undefined);
                    self.promise_settle(&promise, PromiseState::Rejected, value);
                }
                Ok(Value::Undefined)
            }
            NativeState::PromiseAggregate {
                id,
                index,
                fulfilled,
            } => Ok(self
                .dispatch_aggregation(id, index, fulfilled, args, module)
                .unwrap_or(Ok(Value::Undefined))?),
            NativeState::PromiseCapability(id) => {
                self.state.capabilities.insert(
                    id,
                    crate::vm::PromiseCapability {
                        promise: Value::Undefined,
                        resolve: args.first().cloned().unwrap_or(Value::Undefined),
                        reject: args.get(1).cloned().unwrap_or(Value::Undefined),
                    },
                );
                Ok(Value::Undefined)
            }
            NativeState::RegExpGetter(prop) => {
                crate::vm::exotic::regexp::regexp_prototype_getter(this, prop.as_str())
            }
            NativeState::PromiseFinally { id, on_rejected } => {
                let callback = self.state.finally_handlers.get(&id).cloned();
                let argument = args.first().cloned().unwrap_or(Value::Undefined);
                if let Some(cb) = callback {
                    self.invoke(&cb, Value::Undefined, &[], module)?;
                    if on_rejected {
                        return Err(RuntimeError::Thrown(argument));
                    }
                    return Ok(argument);
                }
                Ok(Value::Undefined)
            }
        }
    }

    /// 原生内建的**唯一**调用入口（`[[Call]]` 与 `CallMethod` 都走这里）。
    ///
    /// 已迁移的内建直接调它自带的实现；`entry` 为 `None` 的那批仍交给
    /// `call_native_by_name` 按名字分派 —— 每迁一族就少一批，最后这条回退消失。
    pub(crate) fn invoke_native(
        &mut self,
        callee: &Value,
        this: Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        // 原生内建入口同样跨安全点：`entry.call` 里的实现可能通过 getter /
        // valueOf 回调进 JS 并触发 GC，callee/this/args 必须入根（§3.6）。
        let mut roots = self.roots();
        roots.push(callee);
        roots.push(&this);
        for arg in args {
            roots.push(arg);
        }
        let entry = match callee {
            Value::Object(obj_ref) => obj_ref
                .borrow()
                .as_native_function()
                .map(|f| f.spec().call),
            _ => None,
        };
        let Some(entry) = entry else {
            return Err(RuntimeError::InternalError(
                "invoke_native: callee is not a native".to_string(),
            ));
        };
        // 与 `call_native_by_name` 同样按对象形态传参：
        // 函数对象，`Object.keys(fn)` / `Object.getOwnPropertyDescriptor(fn, …)`
        // 才看得到它（`ToObject` 对裸函数引用是原样透传的）。
        let boxed_args: Vec<Value> = args.iter().map(|a| a.clone()).collect();
        let this = this.clone();
        entry.call(self, &this, &boxed_args, module)
    }
}
