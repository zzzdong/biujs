use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::rc::Rc;

use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::property::{ObjectKind, PropertyDescriptor, PropertyError, PropertyKey};
use crate::vm::value::Value;
use crate::vm::RuntimeError;

/// ValueRef — shorthand for a reference-counted mutable JS value
pub type ValueRef = Rc<RefCell<Value>>;

/// 内部调优阈值：超过它的索引进入稀疏存储。不是可观察语义，也不再产生错误。
const SPARSE_INDEX_THRESHOLD: usize = 1 << 20;

/// 需要按下标整体重排的操作（`splice`/`reverse`/`shift`/`unshift`）必须先
/// 物化索引快照。超过这个长度就返回 RangeError，绝不让无界 `length` 变成
/// 无界分配（release 是 panic=abort，一次 abort 会带走整个分片）。
const MAX_RENUMBER_LEN: usize = 1 << 22;

/// 数组索引属性的单一所有者。
///
/// 所有 `[[Get]]` / `[[Set]]` / `[[DefineOwnProperty]]` / `[[Delete]]` 的索引
/// 分支都经过这里；`properties` 只保留非索引自有属性。旧实现把元素分散在
/// `elements` / `holes` / `properties` 三处，`shift`/`splice` 之类的重排操作
/// 用 `drop_index_property_entries` 清掉索引描述符——accessor 与冻结标志因此
/// 会静默丢失（R5）。这里由 `present`/`rebuild` 统一搬运，描述符不会丢。
///
/// `slots` 是稠密快路径；`entries` 存非默认描述符、accessor 和稀疏尾；
/// `holes` 是 `slots` 内部没有数据属性支撑的下标，尾部洞由 `length` 隐式表达。
#[derive(Debug, Clone, Default)]
struct IndexedElements {
    slots: Vec<Value>,
    holes: BTreeSet<usize>,
    entries: BTreeMap<u32, PropertyDescriptor>,
    sparse: bool,
}

impl IndexedElements {
    fn new() -> Self {
        Self::default()
    }

    fn with_capacity(cap: usize) -> Self {
        Self {
            slots: Vec::with_capacity(cap),
            ..Self::default()
        }
    }

    fn from_vec(vec: Vec<Value>) -> Self {
        Self {
            slots: vec,
            ..Self::default()
        }
    }

    fn from_slots(slots: Vec<Option<Value>>) -> Self {
        let mut out = Self::with_capacity(slots.len());
        for (index, slot) in slots.into_iter().enumerate() {
            match slot {
                Some(value) => out.slots.push(value),
                None => out.set_hole(index),
            }
        }
        out
    }

    /// 每个下标都是默认数据属性、且没有尾部洞时的读族快路径判据。
    fn is_dense(&self, length: usize) -> bool {
        !self.sparse
            && self.holes.is_empty()
            && self.entries.is_empty()
            && self.slots.len() == length
    }

    /// 只读快路径：accessor 元素在此返回 `None`，调用方必须走 `property_get`
    /// 才能执行 getter（与旧 `get()` 的 hole 语义一致）。
    fn get(&self, index: usize) -> Option<&Value> {
        // 稠密集：连空 map/set 的查询都省掉，避免热路径上每个元素两次树查找。
        if self.entries.is_empty() && self.holes.is_empty() {
            return self.slots.get(index);
        }
        if let Some(desc) = self.entries.get(&(index as u32)) {
            return desc.is_data_descriptor().then_some(&desc.value);
        }
        if self.holes.contains(&index) {
            return None;
        }
        self.slots.get(index)
    }

    /// 只有**非默认**描述符才存在这里；默认数据元素由 `slots` 表达。
    fn entry(&self, index: usize) -> Option<&PropertyDescriptor> {
        if self.entries.is_empty() {
            return None;
        }
        self.entries.get(&(index as u32))
    }

    /// `[[Set]]` 命中已有描述符：只改 value，保留 attributes，并同步稠密槽。
    fn set_entry_value(&mut self, index: usize, value: Value) {
        if let Some(desc) = self.entries.get_mut(&(index as u32)) {
            desc.value = value.clone();
        }
        if !self.sparse && index < self.slots.len() {
            self.slots[index] = value;
        }
    }

    fn dense_slice(&self) -> &[Value] {
        &self.slots
    }

    fn has(&self, index: usize) -> bool {
        if self.entries.is_empty() && self.holes.is_empty() {
            return index < self.slots.len();
        }
        self.entries.contains_key(&(index as u32))
            || (index < self.slots.len() && !self.holes.contains(&index))
    }

    fn grow_slots_to(&mut self, index: usize) {
        if self.sparse || index >= SPARSE_INDEX_THRESHOLD {
            self.sparse = true;
            return;
        }
        if index >= self.slots.len() {
            let old = self.slots.len();
            self.slots.resize(index + 1, Value::Undefined);
            for hole in old..index {
                self.holes.insert(hole);
            }
        }
    }

    fn set_data(&mut self, index: usize, value: Value) {
        self.grow_slots_to(index);
        if self.sparse {
            self.entries
                .insert(index as u32, PropertyDescriptor::data_descriptor(value));
            return;
        }
        self.holes.remove(&index);
        self.entries.remove(&(index as u32));
        self.slots[index] = value;
    }

    fn define(&mut self, index: usize, desc: PropertyDescriptor) {
        self.grow_slots_to(index);
        if self.sparse {
            self.entries.insert(index as u32, desc);
            return;
        }
        if desc.is_accessor_descriptor() {
            self.holes.insert(index);
            self.slots[index] = Value::Undefined;
            self.entries.insert(index as u32, desc);
        } else if desc.writable && desc.enumerable && desc.configurable {
            self.entries.remove(&(index as u32));
            self.holes.remove(&index);
            self.slots[index] = desc.value;
        } else {
            self.holes.remove(&index);
            self.slots[index] = desc.value.clone();
            self.entries.insert(index as u32, desc);
        }
    }

    fn set_hole(&mut self, index: usize) {
        self.grow_slots_to(index);
        if self.sparse {
            self.entries.remove(&(index as u32));
            return;
        }
        self.entries.remove(&(index as u32));
        self.holes.insert(index);
        self.slots[index] = Value::Undefined;
    }

    fn delete(&mut self, index: usize) {
        self.entries.remove(&(index as u32));
        if index < self.slots.len() {
            self.holes.insert(index);
            self.slots[index] = Value::Undefined;
        }
    }

    /// 尾部洞变成真实槽位：只有需要按下标重排的操作才调用。
    fn materialize(&mut self, length: usize) {
        if self.sparse || length <= self.slots.len() {
            return;
        }
        let old = self.slots.len();
        self.slots.resize(length, Value::Undefined);
        for hole in old..length {
            self.holes.insert(hole);
        }
    }

    fn truncate(&mut self, new_len: usize) {
        self.slots.truncate(new_len);
        self.holes.retain(|&index| index < new_len);
        self.entries.retain(|&index, _| (index as usize) < new_len);
        if !self.sparse || self.entries.is_empty() {
            self.sparse = false;
        }
    }

    fn index_keys(&self) -> Vec<u32> {
        let mut keys: Vec<u32> = (0..self.slots.len())
            .filter(|index| !self.holes.contains(index))
            .map(|index| index as u32)
            .collect();
        keys.extend(self.entries.keys().copied());
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    /// 每个下标的完整快照；`None` 表示洞。重排操作只能经由这里搬运。
    fn present(&self, length: usize) -> Vec<Option<PropertyDescriptor>> {
        let mut end = self.slots.len().max(length);
        if let Some(last) = self.entries.keys().max() {
            end = end.max(*last as usize + 1);
        }
        let mut out = vec![None; end];
        for (index, value) in self.slots.iter().enumerate() {
            if !self.holes.contains(&index) {
                out[index] = Some(PropertyDescriptor::data_descriptor(value.clone()));
            }
        }
        for (index, desc) in &self.entries {
            if (*index as usize) < end {
                out[*index as usize] = Some(desc.clone());
            }
        }
        out
    }

    fn rebuild(&mut self, slots: Vec<Option<PropertyDescriptor>>) {
        self.slots.clear();
        self.holes.clear();
        self.entries.clear();
        self.sparse = false;
        for (index, slot) in slots.into_iter().enumerate() {
            match slot {
                Some(desc) => self.define(index, desc),
                None => self.set_hole(index),
            }
        }
    }

    fn shift(&mut self, length: usize) -> Value {
        self.materialize(length);
        if self.is_dense(length) && !self.slots.is_empty() {
            return self.slots.remove(0);
        }
        let mut slots = self.present(length);
        let first = slots
            .first()
            .and_then(|slot| slot.as_ref().map(|desc| desc.value.clone()))
            .unwrap_or(Value::Undefined);
        if !slots.is_empty() {
            slots.remove(0);
        }
        self.rebuild(slots);
        first
    }

    fn unshift(&mut self, value: Value, length: usize) {
        self.materialize(length);
        if self.is_dense(length) {
            self.slots.insert(0, value);
            return;
        }
        let mut slots = self.present(length);
        slots.insert(0, Some(PropertyDescriptor::data_descriptor(value)));
        self.rebuild(slots);
    }

    /// 与 `Array.prototype.splice` 同语义：返回被删元素的快照，重建索引区。
    fn splice(
        &mut self,
        start: usize,
        delete_count: usize,
        insert_items: &[Value],
        length: usize,
    ) -> Vec<Value> {
        self.materialize(length);
        let start = start.min(self.slots.len());
        let end = start.saturating_add(delete_count).min(self.slots.len());
        // 稠密数组直接切 `Vec<Value>`：普通 splice 不必为每新建一个
        // PropertyDescriptor 快照（test262 墙钟上这是主要开销）。
        if self.is_dense(length) {
            return self
                .slots
                .splice(start..end, insert_items.iter().cloned())
                .collect();
        }
        let mut slots = self.present(length);
        let removed: Vec<Value> = slots[start..end]
            .iter()
            .filter_map(|slot| slot.as_ref().map(|desc| desc.value.clone()))
            .collect();
        let inserted: Vec<Option<PropertyDescriptor>> = insert_items
            .iter()
            .cloned()
            .map(|value| Some(PropertyDescriptor::data_descriptor(value)))
            .collect();
        slots.splice(start..end, inserted);
        self.rebuild(slots);
        removed
    }

    fn freeze_all(&mut self) {
        for desc in self.entries.values_mut() {
            desc.configurable = false;
            if desc.is_data_descriptor() {
                desc.writable = false;
            }
        }
        for index in 0..self.slots.len() {
            if self.holes.contains(&index) || self.entries.contains_key(&(index as u32)) {
                continue;
            }
            self.entries.insert(
                index as u32,
                PropertyDescriptor {
                    value: self.slots[index].clone(),
                    writable: false,
                    enumerable: true,
                    configurable: false,
                    getter: None,
                    setter: None,
                },
            );
        }
    }

    fn seal_all(&mut self) {
        for desc in self.entries.values_mut() {
            desc.configurable = false;
        }
        for index in 0..self.slots.len() {
            if self.holes.contains(&index) || self.entries.contains_key(&(index as u32)) {
                continue;
            }
            self.entries.insert(
                index as u32,
                PropertyDescriptor {
                    value: self.slots[index].clone(),
                    writable: true,
                    enumerable: true,
                    configurable: false,
                    getter: None,
                    setter: None,
                },
            );
        }
    }
}

// ─────────────────────────────────────────────────────────
// JSObject trait
// ─────────────────────────────────────────────────────────

/// Core trait for all JS object types.
///
/// All JS objects (Ordinary, Array, Function, etc.) implement this trait.
/// Objects are stored as `Gc<Object>` inside `Value::Object`.
///
/// 这是**内部**静态分发接口，不是给嵌入方扩展用的口子：`Object` 是封闭枚举，
/// 只有 20 个变体各实现一次；外部实现 `JSObject` 也不会被任何地方调用。所以
/// 这里不再挂 `Any`（`as_any` / `downcast` 已经改成了 `Object::as_<变体>()`），
/// trait 上的方法只有真正被 `forward!` 转发的那 15 个。
pub trait JSObject: fmt::Debug {
    /// Returns the runtime kind of this object (Ordinary, Array, Function, etc.)
    fn kind(&self) -> ObjectKind;

    // ── Property operations ──

    /// Get a property descriptor by key
    fn property_get(&self, key: &PropertyKey) -> Option<PropertyDescriptor>;

    /// Set a property value, creating or updating as needed
    /// 可变路径带堆：形状迁移（1B 的 Shape）要按 VM 共享形状表，而形状表挂在
    /// 堆上；`&mut self` 拿不到它。
    fn property_set(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        value: Value,
    ) -> Result<bool, PropertyError>;

    /// Install a property with a full descriptor (`Object.defineProperty`).
    ///
    /// `OrdinaryObject`（以及委托给它的函数 / Date / Promise…）把默认属性放在
    /// shape 槽位、非默认属性放在 `attrs` 或字典模式；其余变体暂时仍用
    /// `PropertyTable`。两条路都必须保住描述符的
    /// (`writable`/`enumerable`/`configurable`, getter, setter) —— 类构造器是
    /// `FunctionObject`，`static get x()` 就走这条路径。
    fn define_property(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        desc: PropertyDescriptor,
    ) -> Result<bool, PropertyError>;

    /// Delete a property, returns true if the property was successfully deleted
    fn property_delete(&mut self, heap: &mut Heap, key: &PropertyKey) -> bool;

    /// `[[GetOwnProperty]]` 的存在性判定：**只看自有属性，不含原型链**。
    ///
    /// 名字里带 `own` 是刻意的。ES 的 `[[HasProperty]]`（`in` / `Reflect.has`）
    /// 必须沿链走，那是 `VM::object_has_property` 与
    /// `prototype::internal_has_property` 的事。这个方法以前叫 `has_property`，
    /// 与 `[[HasProperty]]` 同名却只查自有 —— 新代码很容易把"只查自有"当成
    /// "包含继承"，而且编译器不会提醒。
    fn has_own_property(&self, key: &PropertyKey) -> bool;

    /// Get all own property keys (not from prototype)
    fn own_keys(&self) -> Vec<PropertyKey>;

    // ── Prototype operations ──

    /// Get the prototype ([[Prototype]] internal slot)
    fn get_prototype(&self) -> Option<Gc<Object>>;

    /// Set the prototype (`[[SetPrototypeOf]]`), answering whether it took
    /// effect (ES 10.1.2.1).
    ///
    /// The boolean is what `Reflect.setPrototypeOf` returns and what
    /// `Object.setPrototypeOf` turns into a TypeError — dropping it (as the
    /// `()` signature used to) forced those two call sites to re-derive the
    /// "non-extensible ⇒ failure" rule on their own, and they drifted.
    /// The cycle check stays with the caller (it walks *other* objects).
    fn set_prototype(&mut self, proto: Option<Gc<Object>>) -> bool;

    // ── Extensibility ──

    /// Check if the object is extensible (can accept new properties)
    fn is_extensible(&self) -> bool;

    /// Prevent extensions on this object
    fn prevent_extensions(&mut self);

    /// Check if the object is frozen
    fn is_frozen(&self) -> bool;

    /// Freeze the object
    fn freeze(&mut self);

    /// Check if the object is sealed
    fn is_sealed(&self) -> bool;

    /// Seal the object
    fn seal(&mut self);

    // ── Type information ──

    /// Returns the typeof result for this object ("object" or "function")
    fn type_of(&self) -> &'static str {
        "object"
    }

    /// Returns the [[Class]] name (for Object.prototype.toString)
    fn class_name(&self) -> &'static str {
        "Object"
    }

    /// ToPrimitive abstract operation (ES6 7.1.1).
    ///
    /// Converts the object to a primitive value. The `hint` is one of
    /// `"default"`, `"number"`, or `"string"`.
    ///
    /// The default implementation tries `valueOf()` then `toString()` via
    /// the prototype chain. Override for custom behavior (e.g. Date uses
    /// `"string"` hint for `"default"`).
    fn to_primitive(&self, _hint: &str) -> Result<Value, String> {
        // OrdinaryToPrimitive (ES6 7.1.1.1)
        // With no builtins installed, we try the prototype chain for valueOf/toString.
        // Since we can't call functions yet, we use a fallback approach:
        // 1. Try to find a primitive through valueOf (lookup via internal_get)
        // 2. Then try toString
        // 3. Fall back to to_js_string representation

        // For now, since function calls aren't implemented,
        // the prototype chain won't have callable valueOf/toString.
        // Return an error to let the caller use the to_js_string fallback.
        // 这条通道返回的是 `String`（ToPrimitive 的错误不是属性操作的错误）。
        Err("ToPrimitive: function calls not available".to_string())
    }
}

/// 为「内嵌一个 `OrdinaryObject`（或另一个已实现 `JSObject` 的 base）」的变体
/// 生成整套委托实现。新增普通变体只需一行：
/// `delegate_js_object!(Ty, base, ObjectKind::X, "X", "object");`
///
/// 只有真正需要 exotic 行为的变体（Array 索引、String 包装虚拟属性、Proxy、
/// Global…）才手写 `impl JSObject`；15 个存储方法只在这一处维护。
/// `to_primitive` 用 trait 默认实现（需要函数重入的走 VM）。
macro_rules! delegate_js_object {
    // 绝大多数内建对象 `typeof` 都是 "object"。
    ($ty:ty, $base:ident, $kind:expr, $class:expr) => {
        delegate_js_object!($ty, $base, $kind, $class, "object");
    };
    ($ty:ty, $base:ident, $kind:expr, $class:expr, $type_of:expr) => {
        impl JSObject for $ty {
            fn kind(&self) -> ObjectKind {
                $kind
            }
            fn property_get(&self, key: &PropertyKey) -> Option<PropertyDescriptor> {
                self.$base.property_get(key)
            }
            fn property_set(
                &mut self,
                heap: &mut Heap,
                key: PropertyKey,
                value: Value,
            ) -> Result<bool, PropertyError> {
                self.$base.property_set(heap, key, value)
            }
            fn define_property(
                &mut self,
                heap: &mut Heap,
                key: PropertyKey,
                desc: PropertyDescriptor,
            ) -> Result<bool, PropertyError> {
                self.$base.define_property(heap, key, desc)
            }
            fn property_delete(&mut self, heap: &mut Heap, key: &PropertyKey) -> bool {
                self.$base.property_delete(heap, key)
            }
            fn has_own_property(&self, key: &PropertyKey) -> bool {
                self.$base.has_own_property(key)
            }
            fn own_keys(&self) -> Vec<PropertyKey> {
                self.$base.own_keys()
            }
            fn get_prototype(&self) -> Option<Gc<Object>> {
                self.$base.get_prototype()
            }
            fn set_prototype(&mut self, proto: Option<Gc<Object>>) -> bool {
                self.$base.set_prototype(proto)
            }
            fn is_extensible(&self) -> bool {
                self.$base.is_extensible()
            }
            fn prevent_extensions(&mut self) {
                self.$base.prevent_extensions();
            }
            fn is_frozen(&self) -> bool {
                self.$base.is_frozen()
            }
            fn freeze(&mut self) {
                self.$base.freeze();
            }
            fn is_sealed(&self) -> bool {
                self.$base.is_sealed()
            }
            fn seal(&mut self) {
                self.$base.seal();
            }
            fn type_of(&self) -> &'static str {
                $type_of
            }
            fn class_name(&self) -> &'static str {
                $class
            }
        }
    };
}

// ─────────────────────────────────────────────────────────
// PropertyTable — own properties with a spec-ordered key list
// ─────────────────────────────────────────────────────────

/// `Some(i)` when `key` is a canonical array index (ES `ArrayIndex`).
///
/// The index is an integer string in `0 ..= 2^32 - 2` that round-trips through
/// its numeric value, so `"0"`/`"42"` qualify while `"01"`, `"-0"`, `"1.0"` and
/// `"4294967295"` do not.
fn array_index_of(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 {
        return None;
    }
    let index: u32 = key.parse().ok()?;
    if index == u32::MAX {
        return None;
    }
    // `parse` accepts forms such as `+7` or `007`; only the canonical spelling
    // counts as an array index.
    (index.to_string() == key).then_some(index)
}

/// Own properties of an object, in creation order.
///
/// Property *order* is observable (`Object.getOwnPropertyNames`, `for-in`,
/// `Object.keys`, …). ES `OrdinaryOwnPropertyKeys` defines it as: array indices
/// ascending, then the remaining string keys in creation order, then symbol keys
/// in creation order. A bare `BTreeMap` cannot express that, so the map (fast
/// lookup) is paired with a creation-order list.
#[derive(Debug, Clone, Default)]
pub(crate) struct PropertyTable {
    values: BTreeMap<PropertyKey, PropertyDescriptor>,
    creation_order: Vec<PropertyKey>,
}

impl PropertyTable {
    pub(crate) fn new() -> Self {
        Self::default()
    }
}

impl FromIterator<(PropertyKey, PropertyDescriptor)> for PropertyTable {
    fn from_iter<I: IntoIterator<Item = (PropertyKey, PropertyDescriptor)>>(iter: I) -> Self {
        let mut table = PropertyTable::new();
        for (key, desc) in iter {
            table.insert(key, desc);
        }
        table
    }
}

/// ES `OrdinaryOwnPropertyKeys`：索引键升序在前，其余字符串键按创建顺序，符号键
/// 最后。形状（`Shape::keys`）记的是创建顺序，属性表记的也是创建顺序，所以两处
/// 共用这一遍排序。
pub(crate) fn es_own_key_order(creation_order: &[PropertyKey]) -> Vec<PropertyKey> {
    let mut indices: Vec<(u32, PropertyKey)> = Vec::new();
    let mut strings: Vec<PropertyKey> = Vec::new();
    let mut symbols: Vec<PropertyKey> = Vec::new();

    for key in creation_order {
        // `array_index()` 是唯一的索引判定（规范形式），`Index` 与字符串形式的
        // 规范索引在这里走同一条路。
        match key.array_index() {
            Some(index) => indices.push((index, *key)),
            None => match key {
                PropertyKey::Str(_) => strings.push(*key),
                _ => symbols.push(*key),
            },
        }
    }

    indices.sort_by_key(|(index, _)| *index);
    let mut ordered: Vec<PropertyKey> = indices.into_iter().map(|(_, key)| key).collect();
    ordered.extend(strings);
    ordered.extend(symbols);
    ordered
}

impl PropertyTable {

    pub(crate) fn get(&self, key: &PropertyKey) -> Option<&PropertyDescriptor> {
        self.values.get(key)
    }

    pub(crate) fn get_mut(&mut self, key: &PropertyKey) -> Option<&mut PropertyDescriptor> {
        self.values.get_mut(key)
    }

    pub(crate) fn contains_key(&self, key: &PropertyKey) -> bool {
        self.values.contains_key(key)
    }

    /// Insert or replace a property, remembering a first-time key's position.
    pub(crate) fn insert(&mut self, key: PropertyKey, desc: PropertyDescriptor) {
        if self.values.insert(key.clone(), desc).is_none() {
            self.creation_order.push(key);
        }
    }

    pub(crate) fn remove(&mut self, key: &PropertyKey) -> Option<PropertyDescriptor> {
        let removed = self.values.remove(key);
        if removed.is_some() {
            self.creation_order.retain(|existing| existing != key);
        }
        removed
    }

    /// Keys in `OrdinaryOwnPropertyKeys` order.
    pub(crate) fn keys(&self) -> Vec<PropertyKey> {
        es_own_key_order(&self.creation_order)
    }
}

// ─────────────────────────────────────────────────────────
// Property descriptor validation (ES 6.1.7.3 / 9.1.6.3)
// ─────────────────────────────────────────────────────────

/// ES `SameValue` (7.2.9): like `===` but `NaN` equals `NaN` and `+0`/`-0`
/// are distinct.
pub(crate) fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if x.is_nan() && y.is_nan() {
                true
            } else if *x == 0.0 && *y == 0.0 {
                x.is_sign_positive() == y.is_sign_positive()
            } else {
                x == y
            }
        }
        _ => a.strict_eq(b),
    }
}

/// Validation half of `ValidateAndApplyOwnPropertyDescriptor` for an *existing*
/// property: may `desc` be applied over `current`?
///
/// Callers perform the apply step themselves (insert/replace), so this only
/// decides. The rejection reason doubles as the JS-visible error message.
pub(crate) fn validate_property_redefinition(
    current: &PropertyDescriptor,
    desc: &PropertyDescriptor,
) -> Result<(), PropertyError> {
    if current.configurable {
        return Ok(());
    }
    if desc.configurable {
        return Err(PropertyError::type_error("Cannot redefine non-configurable property"));
    }
    if desc.enumerable != current.enumerable {
        return Err(PropertyError::type_error("Cannot redefine non-configurable property"));
    }
    if desc.is_accessor_descriptor() {
        if current.is_data_descriptor() {
            return Err(PropertyError::type_error("Cannot redefine non-configurable property: accessor over data"));
        }
        if let (Some(d), Some(c)) = (&desc.getter, &current.getter) {
            if !same_value(d, c) {
                return Err(PropertyError::type_error("Cannot redefine non-configurable property: different getter"));
            }
        }
        if let (Some(d), Some(c)) = (&desc.setter, &current.setter) {
            if !same_value(d, c) {
                return Err(PropertyError::type_error("Cannot redefine non-configurable property: different setter"));
            }
        }
        if desc.getter.is_some() && current.getter.is_none() {
            return Err(PropertyError::type_error("Cannot redefine non-configurable property: added getter"));
        }
        if desc.setter.is_some() && current.setter.is_none() {
            return Err(PropertyError::type_error("Cannot redefine non-configurable property: added setter"));
        }
        return Ok(());
    }
    if current.is_accessor_descriptor() {
        // A data (or generic) descriptor over an existing accessor.
        return Err(PropertyError::type_error("Cannot redefine non-configurable property: data over accessor"));
    }
    if !current.writable {
        if !same_value(&desc.value, &current.value) {
            return Err(PropertyError::type_error("Cannot redefine the value of a non-writable property"));
        }
        if desc.writable {
            return Err(PropertyError::type_error("Cannot make a non-writable property writable"));
        }
    }
    Ok(())
}

/// ES `TestIntegrityLevel(O, "frozen")`: every own property is
/// non-configurable (and non-writable when it is data) and the object itself
/// is non-extensible. An object with *no* own properties therefore inherits
/// the answer from its extensibility alone.
fn is_frozen_desc_set<T: JSObject + ?Sized>(obj: &T) -> bool {
    if obj.is_extensible() {
        return false;
    }
    obj.own_keys().iter().all(|key| {
        obj.property_get(key)
            .is_some_and(|desc| !desc.configurable && (!desc.is_data_descriptor() || !desc.writable))
    })
}

/// `TestIntegrityLevel(O, "sealed")`: every own property is non-configurable
/// and the object is non-extensible.
fn is_sealed_desc_set<T: JSObject + ?Sized>(obj: &T) -> bool {
    if obj.is_extensible() {
        return false;
    }
    obj.own_keys()
        .iter()
        .all(|key| obj.property_get(key).is_some_and(|desc| !desc.configurable))
}

// ─────────────────────────────────────────────────────────
// OrdinaryObject — standard JS object
// ─────────────────────────────────────────────────────────

/// 每个对象的公共头部（1B）。
///
/// 以前 `prototype` / `extensible` / `frozen` / `sealed` 在 7 个变体里各存一份，
/// 另有 7 个变体内嵌一个 `OrdinaryObject`（`base`）间接持有 —— 于是"取原型"有两条
/// 路，冻结/密封要同步三个布尔，"能不能加属性"每个变体各写一遍。现在只有一处。
///
/// 下一步（Shape）会把 `shape` / `slots` 也放进来，属性字典降级为 `Dictionary`
/// fallback；那时这里就是对象模型真正的公共前缀。
/// 两个原型槽是否指向同一个对象（`None` 与 `None` 相等）。
fn same_prototype(a: &Option<Gc<Object>>, b: &Option<Gc<Object>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Gc::ptr_eq(x, y),
        _ => false,
    }
}

#[derive(Debug, Clone)]
pub struct ObjectHeader {
    prototype: Option<Gc<Object>>,
    extensible: bool,
    frozen: bool,
    sealed: bool,
}

impl ObjectHeader {
    /// 新对象默认：无原型、可扩展、未冻结、未密封。
    pub fn new() -> Self {
        Self {
            prototype: None,
            extensible: true,
            frozen: false,
            sealed: false,
        }
    }

    pub fn with_prototype(prototype: Gc<Object>) -> Self {
        Self {
            prototype: Some(prototype),
            ..Self::new()
        }
    }

    /// 变体从外面拿到的是 `Option<Gc<Object>>`（注册时原型表可能还没建好），所以
    /// 这才是它们真正会用的构造入口。
    pub fn with_optional_prototype(prototype: Option<Gc<Object>>) -> Self {
        Self {
            prototype,
            ..Self::new()
        }
    }

    pub fn prototype(&self) -> Option<Gc<Object>> {
        self.prototype.clone()
    }

    /// `[[SetPrototypeOf]]`（ES 10.1.2.1 的第 1–3 步）。
    ///
    /// 返回"这次设置是否成立"：
    /// - 与当前原型相同 ⇒ `true`（即使对象已经不可扩展 —— 规范在检查可扩展性
    ///   之前就返回 `true`）；
    /// - 不可扩展（含已冻结 / 已密封，两者都会清掉 `extensible`）⇒ `false`，
    ///   原型保持不变；
    /// - 否则写入并返回 `true`。
    ///
    /// **第 6 步的环检测不在这里**：它要沿*其他*对象的原型链走，而头部只有自己
    /// 的字段。判定在 `prototype::prototype_chain_contains`，两个调用方共用。
    pub fn set_prototype(&mut self, prototype: Option<Gc<Object>>) -> bool {
        if same_prototype(&self.prototype, &prototype) {
            return true;
        }
        if !self.extensible {
            return false;
        }
        self.prototype = prototype;
        true
    }

    pub fn is_extensible(&self) -> bool {
        self.extensible
    }

    pub fn prevent_extensions(&mut self) {
        self.extensible = false;
    }

    pub fn is_frozen(&self) -> bool {
        self.frozen
    }

    /// 冻结 = 密封 + 数据属性只读。变体里"把元素也标成只读"的那部分仍由变体自己
    /// 做（`ArrayObject::freeze` 要把密集元素标成 `writable: false`）。
    pub fn freeze(&mut self) {
        self.frozen = true;
        self.sealed = true;
        self.extensible = false;
    }

    pub fn is_sealed(&self) -> bool {
        self.sealed
    }

    /// 密封 = 不可配置 + 不可扩展（值仍可写）。
    pub fn seal(&mut self) {
        self.sealed = true;
        self.extensible = false;
    }
}

impl Default for ObjectHeader {
    fn default() -> Self {
        Self::new()
    }
}

/// Standard JS object with named properties, prototype chain, and extensibility.
///
/// # 属性存在哪里
///
/// 两条路径（1B 的 Shape）：
///
/// - **快速模式**：[`Shape`](crate::vm::shape::Shape) 给出"属性名 → 槽位"，值以裸
///   `Value` 存在 `slots` 里；只有属性**不是默认属性**（accessor / 只读 / 不可枚举 /
///   不可配置）时才需要一份完整描述符，那些放在 `attrs`（通常为空）。
/// - **字典模式**：删过属性之后（`delete o.x`）降级成一张 `PropertyTable`，所有属性
///   回到表里，`shape` / `slots` / `attrs` 停用。V8 也是这么做的 —— 删除会打乱布局，
///   硬留在快速模式只会让形状越分越碎。
///
/// 形状的 root 挂在堆上（**按 VM 共享**，因为 atom 是 per-heap 的），所以对象创建时
/// 不需要它：`shape: None` 就是"还没有属性"，第一次加属性时才从 `heap.root_shape()`
/// 起一条链（可变路径现在都拿得到堆）。
#[derive(Debug, Clone)]
pub struct OrdinaryObject {
    header: ObjectHeader,
    /// 快速模式的形状。`None` = 还没有任何属性。
    shape: Option<Rc<crate::vm::shape::Shape>>,
    /// 快速模式的属性值，下标即形状里的槽位。
    slots: Vec<Value>,
    /// 快速模式下的**非默认**属性。
    attrs: PropertyTable,
    /// 字典模式（`delete` 之后）。有值时快速模式的三个字段都停用。
    dict: Option<PropertyTable>,
    /// `[[Class]]` as reported by `Object.prototype.toString` (ES 19.1.3.6).
    /// `"Object"` for everything the engine creates except error instances,
    /// which all report `"Error"`.
    class_name: &'static str,
}

impl OrdinaryObject {
    pub fn new() -> Self {
        Self {
            header: ObjectHeader::new(),
            shape: None,
            slots: Vec::new(),
            attrs: PropertyTable::new(),
            dict: None,
            class_name: "Object",
        }
    }

    /// An ordinary object with a non-default `[[Class]]`.
    pub fn with_class_name(class_name: &'static str) -> Self {
        Self {
            class_name,
            ..Self::new()
        }
    }

    pub fn with_prototype(proto: Gc<Object>) -> Self {
        Self {
            header: ObjectHeader::with_prototype(proto),
            ..Self::new()
        }
    }

    /// 构造期直接装原型（`None` = 空原型链）。
    ///
    /// 内建原型对象（`Object.prototype` / `Array.prototype` / …）以前是单独的
    /// `Object::Proto` 变体，但它与 `Ordinary` 的差别只有 `class_name`，而
    /// `class_name: "Object"` 正是默认值 —— 于是那个变体只是重复了一份变体 +
    /// 一整份手写的 `impl JSObject`。
    pub fn with_optional_prototype(proto: Option<Gc<Object>>) -> Self {
        Self {
            header: ObjectHeader::with_optional_prototype(proto),
            ..Self::new()
        }
    }

    pub fn from_map(map: BTreeMap<PropertyKey, Value>) -> Self {
        let properties = map
            .into_iter()
            .map(|(k, v)| (k, PropertyDescriptor::data_descriptor(v)))
            .collect();
        Self {
            dict: Some(properties),
            ..Self::new()
        }
    }

    /// 构造期直接安装一批**非默认**描述符，不需要堆。
    ///
    /// 内建函数对象的 `length` / `name` 就是这样装的：它们是只读属性
    /// （`{writable:false, enumerable:false, configurable:true}`），而构造期拿不到
    /// `&mut Heap`（形状 root 挂在堆上）。这条路径直接进**字典模式** ——
    /// 字典模式本来就是合法的常驻形态（`delete` 之后也会转进来），代价只是没有
    /// 槽位快路径，而内建函数对象只有个位数属性。
    ///
    /// 之后 `property_set` / `define_property` 全部走字典分支，语义由
    /// `OrdinaryObject` 统一提供。以前 `NativeFunctionObject` 自己那份
    /// `property_set` 无条件覆盖成默认描述符，`Array.isArray.length = 9` 能把
    /// arity 的只读位冲掉。
    pub(crate) fn install_descriptors(
        &mut self,
        entries: impl IntoIterator<Item = (PropertyKey, PropertyDescriptor)>,
    ) {
        let dict = self.dict.get_or_insert_with(PropertyTable::new);
        for (key, desc) in entries {
            dict.insert(key, desc);
        }
    }

    /// 快速模式下 `key` 的槽位（字典模式恒为 `None`）。
    fn slot_of(&self, key: &PropertyKey) -> Option<u32> {
        self.shape.as_ref().and_then(|shape| shape.slot_of(key))
    }

    /// 降级为字典模式：把快速模式的全部属性搬进一张表。
    fn to_dict(&mut self) {
        if self.dict.is_some() {
            return;
        }
        let mut dict = PropertyTable::new();
        if let Some(shape) = self.shape.take() {
            for (index, key) in shape.keys().iter().enumerate() {
                let desc = match self.attrs.get(key) {
                    Some(desc) => desc.clone(),
                    None => PropertyDescriptor::data_descriptor(
                        self.slots.get(index).cloned().unwrap_or(Value::Undefined),
                    ),
                };
                dict.insert(*key, desc);
            }
        }
        // `attrs` 里的键按构造都有槽位；这一遍只是兜底，避免丢属性。
        for key in self.attrs.keys() {
            if dict.contains_key(&key) {
                continue;
            }
            if let Some(desc) = self.attrs.get(&key) {
                dict.insert(key, desc.clone());
            }
        }
        self.slots.clear();
        self.attrs = PropertyTable::new();
        self.dict = Some(dict);
    }

    /// 保证 `key` 有一个槽位（必要时迁移形状），返回槽位下标。
    fn ensure_slot(&mut self, heap: &mut Heap, key: PropertyKey) -> u32 {
        if let Some(slot) = self.slot_of(&key) {
            return slot;
        }
        let (next, slot) = match self.shape.take() {
            Some(shape) => shape.transition(key),
            // 还没有形状：从堆上的空形状起一条链（同布局的对象因此共享形状）。
            None => heap.root_shape().clone().transition(key),
        };
        self.shape = Some(next);
        self.slots.push(Value::Undefined);
        debug_assert_eq!(slot as usize + 1, self.slots.len());
        slot
    }

    /// Install a property with a full descriptor (`Object.defineProperty`).
    ///
    /// Implements the ES `OrdinaryDefineOwnProperty` rules: a redefinition of a
    /// non-configurable property only succeeds when nothing observable changes
    /// (same value on a non-writable data property, same accessor, …); adding
    /// requires extensibility.
    pub fn define_property(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        desc: PropertyDescriptor,
    ) -> Result<bool, PropertyError> {
        if let Some(dict) = self.dict.as_mut() {
            match dict.get(&key) {
                None => {
                    if !self.header.is_extensible() {
                        return Err(PropertyError::type_error("Cannot add property to non-extensible object"));
                    }
                }
                Some(current) => validate_property_redefinition(current, &desc)?,
            }
            dict.insert(key, desc);
            return Ok(true);
        }

        let current = self.property_get(&key);
        match current {
            None => {
                if !self.header.is_extensible() {
                    return Err(PropertyError::type_error("Cannot add property to non-extensible object"));
                }
            }
            Some(current) => validate_property_redefinition(&current, &desc)?,
        }
        // 默认数据描述符（`{writable, enumerable, configurable}` 全真）只占一个槽位；
        // 其余的（含 accessor）额外存一份完整描述符。
        let is_plain_data = !desc.is_accessor_descriptor()
            && desc.writable
            && desc.enumerable
            && desc.configurable;
        let slot = self.ensure_slot(heap, key);
        if is_plain_data {
            self.attrs.remove(&key);
            self.slots[slot as usize] = desc.value;
        } else {
            let value = if desc.is_accessor_descriptor() {
                Value::Undefined
            } else {
                desc.value.clone()
            };
            self.attrs.insert(key, desc);
            self.slots[slot as usize] = value;
        }
        Ok(true)
    }

    /// 冻结 / 密封自己的属性：`freeze` 把数据属性也标成只读，`seal` 只标不可配置。
    ///
    /// 冻结与密封都是稀有一次的操作，所以这里直接把每个属性都搬成"非默认"描述符
    /// （进 `attrs` / `dict`）—— 反正它们本来也都不再是默认属性了。
    fn freeze_or_seal_own_properties(&mut self, also_readonly: bool) {
        if let Some(dict) = self.dict.as_mut() {
            for key in dict.keys() {
                if let Some(desc) = dict.get_mut(&key) {
                    desc.configurable = false;
                    if also_readonly && desc.is_data_descriptor() {
                        desc.writable = false;
                    }
                }
            }
            return;
        }
        let keys = self.own_keys();
        for key in keys {
            let Some(mut desc) = self.property_get(&key) else {
                continue;
            };
            desc.configurable = false;
            if also_readonly && desc.is_data_descriptor() {
                desc.writable = false;
            }
            // 一定是非默认属性了 ⇒ 进 `attrs`（槽位里的值留作备份，读优先用 attrs）。
            self.attrs.insert(key, desc);
        }
    }
}

impl JSObject for OrdinaryObject {
    fn kind(&self) -> ObjectKind {
        ObjectKind::Ordinary
    }


    fn property_get(&self, key: &PropertyKey) -> Option<PropertyDescriptor> {
        if let Some(dict) = &self.dict {
            return dict.get(key).cloned();
        }
        if let Some(desc) = self.attrs.get(key) {
            return Some(desc.clone());
        }
        // 槽位里的值一律是"默认数据属性"（w/e/c 全真）—— 非默认的都在 `attrs`。
        let slot = self.slot_of(key)?;
        self.slots
            .get(slot as usize)
            .cloned()
            .map(PropertyDescriptor::data_descriptor)
    }

    fn property_set(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        value: Value,
    ) -> Result<bool, PropertyError> {
        if self.header.is_frozen() {
            return Err(PropertyError::type_error("Cannot set property on frozen object"));
        }

        // 字典模式
        if let Some(dict) = self.dict.as_mut() {
            if let Some(desc) = dict.get(&key) {
                if !desc.writable {
                    return Err(PropertyError::type_error("Cannot assign to read-only property"));
                }
            } else if !self.header.is_extensible() {
                return Err(PropertyError::type_error("Cannot add property to non-extensible object"));
            }
            dict.insert(key, PropertyDescriptor::data_descriptor(value));
            return Ok(true);
        }

        // 非默认属性：走它的描述符（只读 / accessor 都要按它来），值写回 `attrs`
        // —— 读是优先读 `attrs`，只改槽位会让赋值看起来没生效。
        if self.attrs.contains_key(&key) {
            let desc = self.attrs.get(&key).expect("checked above");
            if desc.is_accessor_descriptor() {
                return Err(PropertyError::type_error("Cannot assign to accessor property"));
            }
            if !desc.writable {
                return Err(PropertyError::type_error("Cannot assign to read-only property"));
            }
            if let Some(slot) = self.slot_of(&key) {
                self.slots[slot as usize] = value.clone();
            }
            self.attrs
                .get_mut(&key)
                .expect("checked above")
                .value = value;
            return Ok(true);
        }
        if let Some(slot) = self.slot_of(&key) {
            self.slots[slot as usize] = value;
            return Ok(true);
        }
        if !self.header.is_extensible() {
            return Err(PropertyError::type_error("Cannot add property to non-extensible object"));
        }
        // 新属性：迁移形状（需要堆）并占一个槽位。
        let slot = self.ensure_slot(heap, key);
        self.slots[slot as usize] = value;
        Ok(true)
    }

    fn define_property(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        desc: PropertyDescriptor,
    ) -> Result<bool, PropertyError> {
        OrdinaryObject::define_property(self, heap, key, desc)
    }

    fn property_delete(&mut self, _heap: &mut Heap, key: &PropertyKey) -> bool {
        if self.header.is_frozen() || self.header.is_sealed() {
            return false;
        }
        // ES 10.1.9.2 步骤 1–2：自有属性本来就不存在 ⇒ `[[Delete]]` **成功**。
        //
        // 顺便：不存在的键不该触发 `to_dict()`。删除是"打乱布局"的操作，删一个
        // 没有的名字却把对象永久打成字典模式，是把 `delete o.missing` 当成了
        // 布局变更 —— 这个分支以前在 `internal_delete` 里被提前挡掉，所以从 JS
        // 看不见，但任何直接调 `property_delete` 的地方都会拿到错误的 false。
        let Some(desc) = self.property_get(key) else {
            return true;
        };
        if !desc.configurable {
            return false;
        }
        // 删除打乱布局 ⇒ 转字典模式，之后所有属性都在一张表里。
        self.to_dict();
        let dict = self.dict.as_mut().expect("刚转过字典模式");
        dict.remove(key);
        true
    }

    fn has_own_property(&self, key: &PropertyKey) -> bool {
        if let Some(dict) = &self.dict {
            return dict.contains_key(key);
        }
        self.attrs.contains_key(key) || self.slot_of(key).is_some()
    }

    fn own_keys(&self) -> Vec<PropertyKey> {
        if let Some(dict) = &self.dict {
            return dict.keys();
        }
        // 形状按创建顺序记着全部键（`attrs` 里的键也都占着槽位）；顺序要按
        // `OrdinaryOwnPropertyKeys` 重排（索引键升序在前）。
        match &self.shape {
            Some(shape) => es_own_key_order(shape.keys()),
            None => Vec::new(),
        }
    }

    fn get_prototype(&self) -> Option<Gc<Object>> {
        self.header.prototype()
    }

    fn set_prototype(&mut self, proto: Option<Gc<Object>>) -> bool {
        // 头部的 `set_prototype` 自己会拒绝不可扩展 / 冻结对象（ES 10.1.2.1）。
        self.header.set_prototype(proto)
    }

    fn is_extensible(&self) -> bool {
        self.header.is_extensible()
    }

    fn prevent_extensions(&mut self) {
        self.header.prevent_extensions();
    }

    fn is_frozen(&self) -> bool {
        is_frozen_desc_set(self)
    }

    fn freeze(&mut self) {
        self.header.freeze();
        // Freezing makes every own property non-configurable, and data
        // properties non-writable as well.
        self.freeze_or_seal_own_properties(true);
    }

    fn is_sealed(&self) -> bool {
        is_sealed_desc_set(self)
    }

    fn seal(&mut self) {
        self.header.seal();
        self.freeze_or_seal_own_properties(false);
    }

    fn class_name(&self) -> &'static str {
        self.class_name
    }
}

impl Default for OrdinaryObject {
    fn default() -> Self {
        Self::new()
    }
}

// ─────────────────────────────────────────────────────────
// ArrayObject — JS array (extends OrdinaryObject)
// ─────────────────────────────────────────────────────────

/// JS Array object.
///
/// Elements are stored at string-keyed indices (e.g. "0", "1", "2").
/// `length` is managed dynamically.
#[derive(Debug, Clone)]
pub struct ArrayObject {
    header: ObjectHeader,
    /// 所有索引属性的唯一所有者：稠密槽、洞、非默认描述符、accessor、稀疏尾。
    elements: IndexedElements,
    /// `length` 与 `elements.slot_len()` 解耦；尾部洞只占数字，不占槽位。
    length: usize,
    /// 只存非索引自有属性（`length` 也不在这里）。
    properties: PropertyTable,
    /// `Object.defineProperty(arr, "length", {writable: false})` 可关闭它。
    length_writable: bool,
    /// 这是 `arguments` 对象（引擎用 `ArrayObject` 承载它的 `length` + 索引）。
    ///
    /// 两个可观察差别：`Object.prototype.toString` 答 `[object Arguments]`，
    /// 而 **`Array.isArray(arguments)` 是 false**（`IsArray` 只认 Array exotic）。
    is_arguments: bool,
}

impl ArrayObject {
    /// 标成 arguments 对象：见 `is_arguments` 字段的文档。
    pub fn mark_arguments(&mut self) {
        self.is_arguments = true;
    }

    pub fn is_arguments(&self) -> bool {
        self.is_arguments
    }

    pub fn new() -> Self {
        Self::with_length(0)
    }

    /// An array of `length` holes: `new Array(n)` / `Array(n)` /
    /// `ArraySpeciesCreate(O, n)`. No slot is allocated for the tail.
    pub fn with_length(length: usize) -> Self {
        Self {
            elements: IndexedElements::new(),
            length,
            properties: PropertyTable::new(),
            length_writable: true,
            is_arguments: false,
            // `Heap::alloc` injects `Array.prototype` from the heap's realm.
            header: ObjectHeader::new(),
        }
    }

    /// `length` still writable, and the array not frozen — the precondition the
    /// mutating `Array.prototype` methods rely on.
    pub fn length_is_writable(&self) -> bool {
        self.length_writable && !self.header.is_frozen()
    }

    fn check_renumber_len(&self) -> Result<(), RuntimeError> {
        if self.length > MAX_RENUMBER_LEN {
            return Err(RuntimeError::RangeError(
                "Array is too large to renumber".to_string(),
            ));
        }
        Ok(())
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            elements: IndexedElements::with_capacity(cap),
            ..Self::with_length(0)
        }
    }

    pub fn from_vec(vec: Vec<Value>) -> Self {
        let length = vec.len();
        Self {
            elements: IndexedElements::from_vec(vec),
            ..Self::with_length(length)
        }
    }

    /// Build from per-index slots: `None` is a hole. Used by `slice` / `concat`
    /// / `map`, which must keep the receiver's holes instead of filling them
    /// with `undefined`.
    pub fn from_slots(slots: Vec<Option<Value>>) -> Self {
        let length = slots.len();
        Self {
            elements: IndexedElements::from_slots(slots),
            ..Self::with_length(length)
        }
    }

    /// `[[Set]]` on an index. Every builtin mutator and the VM's generic path
    /// ends up here, so descriptor writability and the non-writable `length`
    /// guard have exactly one owner.
    pub fn set_element(&mut self, index: usize, value: Value) -> Result<(), RuntimeError> {
        if self.header.is_frozen() {
            return Err(RuntimeError::TypeError(
                "Cannot set property on frozen array".to_string(),
            ));
        }
        if let Some(desc) = self.elements.entry(index) {
            if desc.is_accessor_descriptor() {
                return Err(RuntimeError::TypeError(
                    "Cannot assign to accessor property".to_string(),
                ));
            }
            if !desc.writable {
                return Err(RuntimeError::TypeError(
                    "Cannot assign to read-only property".to_string(),
                ));
            }
            self.elements.set_entry_value(index, value);
            return Ok(());
        }
        // Adding an element at or above `length` is `DefineOwnProperty`, which
        // refuses it while `length` itself is read-only.
        if index >= self.length && !self.length_writable {
            return Err(RuntimeError::TypeError(
                "Cannot add element to an array with a non-writable length".to_string(),
            ));
        }
        self.elements.set_data(index, value);
        self.length = self.length.max(index + 1);
        Ok(())
    }

    /// `push` 在末尾创建元素并写回 `length`；两个动作都要过完整性检查。
    pub fn push(&mut self, value: Value) -> Result<(), RuntimeError> {
        if !self.length_is_writable() {
            return Err(RuntimeError::TypeError(
                "Cannot assign to read-only property 'length'".to_string(),
            ));
        }
        let index = self.length;
        self.set_element(index, value)?;
        self.length = index + 1;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn get(&self, index: usize) -> Option<&Value> {
        self.elements.get(index)
    }

    pub fn get_mut(&mut self, index: usize) -> Option<&mut Value> {
        if self.elements.entry(index).is_some() || self.elements.holes.contains(&index) {
            return None;
        }
        self.elements.slots.get_mut(index)
    }

    /// 只有每个下标都是默认数据属性、且没有尾部洞时给出的连续读快路径。
    pub fn dense_elements(&self) -> Option<&[Value]> {
        if self.elements.is_dense(self.length) {
            Some(self.elements.dense_slice())
        } else {
            None
        }
    }

    /// Join array elements with comma separator (like Array.prototype.toString)
    pub fn join_elements(&self) -> String {
        self.join(",")
    }

    fn read_index_value(&self, index: usize) -> Value {
        self.elements
            .get(index)
            .cloned()
            .or_else(|| {
                self.elements
                    .entry(index)
                    .map(|desc| desc.value.clone())
            })
            .unwrap_or(Value::Undefined)
    }

    /// Mark a dense slot as a hole: it contributes no element (no own key,
    /// `in` reports false), while `length` is unchanged.
    pub fn mark_hole(&mut self, index: usize) {
        self.elements.set_hole(index);
    }

    /// `Array.prototype.pop` 以 `Set(O, "length", len-1, true)` 收尾。
    pub fn pop(&mut self) -> Result<Value, RuntimeError> {
        if !self.length_is_writable() {
            return Err(RuntimeError::TypeError(
                "Cannot assign to read-only property 'length'".to_string(),
            ));
        }
        if self.length == 0 {
            return Ok(Value::Undefined);
        }
        let index = self.length - 1;
        let value = self.read_index_value(index);
        self.elements.truncate(index);
        self.length = index;
        Ok(value)
    }

    pub fn shift(&mut self) -> Result<Value, RuntimeError> {
        self.check_renumber_len()?;
        if !self.length_is_writable() {
            return Err(RuntimeError::TypeError(
                "Cannot assign to read-only property 'length'".to_string(),
            ));
        }
        if self.length == 0 {
            return Ok(Value::Undefined);
        }
        let first = self.elements.shift(self.length);
        self.length -= 1;
        Ok(first)
    }

    pub fn unshift(&mut self, value: Value) -> Result<f64, RuntimeError> {
        self.check_renumber_len()?;
        if !self.length_is_writable() {
            return Err(RuntimeError::TypeError(
                "Cannot assign to read-only property 'length'".to_string(),
            ));
        }
        self.elements.unshift(value, self.length);
        self.length += 1;
        Ok(self.length as f64)
    }

    pub fn index_of(&self, needle: &Value, from_index: usize) -> isize {
        for i in from_index..self.length {
            if self.get(i).is_some_and(|v| v.strict_eq(needle)) {
                return i as isize;
            }
        }
        -1
    }

    pub fn includes(&self, needle: &Value) -> bool {
        // Holes read as `undefined` (ES 23.1.3.13 has no `HasProperty` step).
        (0..self.length).any(|i| {
            let value = self.read_index_value(i);
            value.strict_eq(needle)
                || matches!((&value, needle), (Value::Number(a), Value::Number(b)) if a.is_nan() && b.is_nan())
        })
    }

    /// In-place `Array.prototype.reverse`：`Get`/`Set` 逐对进行，冻结元素若
    /// 值真的变化必须抛错；单元素冻结数组是无害的 no-op。
    pub fn reverse(&mut self) -> Result<(), RuntimeError> {
        self.check_renumber_len()?;
        if self.elements.is_dense(self.length) && !self.header.is_frozen() {
            self.elements.slots.reverse();
            return Ok(());
        }
        let len = self.length;
        for i in 0..len / 2 {
            let j = len - 1 - i;
            let left = self.read_index_value(i);
            let right = self.read_index_value(j);
            self.set_element(i, right)?;
            self.set_element(j, left)?;
        }
        Ok(())
    }

    /// Replace all elements (used by `Array.prototype.sort`).
    pub fn replace_elements(&mut self, elements: Vec<Value>) -> Result<(), RuntimeError> {
        debug_assert_eq!(elements.len(), self.length);
        for (index, value) in elements.into_iter().enumerate() {
            self.set_element(index, value)?;
        }
        Ok(())
    }

    /// `Array.prototype.join`: `null` and `undefined` (and holes) contribute the
    /// empty string (ES 23.1.3.15).
    pub fn join(&self, separator: &str) -> String {
        let render = |v: &Value| match v {
            Value::Undefined | Value::Null => String::new(),
            other => other.to_js_string(),
        };
        if let Some(dense) = self.dense_elements() {
            return dense.iter().map(render).collect::<Vec<_>>().join(separator);
        }
        let mut out = String::new();
        for i in 0..self.length {
            if i > 0 {
                out.push_str(separator);
            }
            if let Some(value) = self.get(i) {
                out.push_str(&render(value));
            }
        }
        out
    }

    pub fn slice(&self, start: usize, end: usize) -> Self {
        let end = end.min(self.length);
        // `Array.prototype.slice` allows `end <= start` (e.g. `a.slice(3, 1)`),
        // which must yield an empty array rather than panicking on a bad range.
        if end <= start {
            return Self::new();
        }
        let slots = (start..end).map(|i| self.get(i).cloned()).collect();
        Self::from_slots(slots)
    }

    pub fn concat(&self, other: &[Value]) -> Self {
        let mut slots: Vec<Option<Value>> = (0..self.length)
            .map(|i| self.get(i).cloned())
            .collect();
        slots.extend(other.iter().cloned().map(Some));
        Self::from_slots(slots)
    }

    /// `Array.prototype.splice`：先过 `length` 完整性检查，再由
    /// `IndexedElements` 统一搬运描述符，不再静默丢弃非默认属性。
    pub fn splice(
        &mut self,
        start: usize,
        delete_count: usize,
        insert_items: &[Value],
    ) -> Result<Vec<Value>, RuntimeError> {
        self.check_renumber_len()?;
        if !self.length_is_writable() {
            return Err(RuntimeError::TypeError(
                "Cannot assign to read-only property 'length'".to_string(),
            ));
        }
        let start = start.min(self.length);
        let end = start.saturating_add(delete_count).min(self.length);
        // `splice` deletes the removed indices; sealed arrays make them
        // non-configurable even though their values stay writable.
        if (start..end).any(|index| {
            self.elements
                .entry(index)
                .is_some_and(|desc| !desc.configurable)
        }) {
            return Err(RuntimeError::TypeError(
                "Cannot delete non-configurable array element".to_string(),
            ));
        }
        let removed = self
            .elements
            .splice(start, end - start, insert_items, self.length);
        self.length = self.length - (end - start) + insert_items.len();
        Ok(removed)
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// ES 10.4.2.4 `ArraySetLength`: change `length`, deleting elements from the
    /// top down on the way down.
    pub fn resize_length(&mut self, new_len: usize) -> bool {
        let old_len = self.length;
        if new_len >= old_len {
            self.length = new_len;
            return true;
        }
        // Only non-configurable *existing* indices can block the shrink; tail
        // holes are not elements and must not make the walk O(length).
        let mut blocker: Option<usize> = None;
        for (&index, desc) in &self.elements.entries {
            let index = index as usize;
            if index >= new_len && !desc.configurable {
                blocker = Some(blocker.map_or(index, |b| b.max(index)));
            }
        }
        let clamped = blocker.map_or(new_len, |index| index + 1);
        self.elements.truncate(clamped);
        self.length = clamped;
        clamped == new_len
    }
}

impl JSObject for ArrayObject {
    fn kind(&self) -> ObjectKind {
        ObjectKind::Array
    }


    fn property_get(&self, key: &PropertyKey) -> Option<PropertyDescriptor> {
        if key.is("length") {
            // Array `length`: writable (until frozen so), non-enumerable,
            // non-configurable (ES 10.4.2.1).
            return Some(PropertyDescriptor {
                value: Value::Number(self.length as f64),
                writable: self.length_writable,
                enumerable: false,
                configurable: false,
                getter: None,
                setter: None,
            });
        }
        // 索引键（`Index` 或规范形式的字符串键）—— 判定只有 `array_index()` 一处。
        if let Some(index) = key.array_index() {
            // 非默认描述符与 accessor 由 `IndexedElements` 独家持有。
            if let Some(desc) = self.elements.entry(index as usize) {
                return Some(desc.clone());
            }
            // 洞必须“不存在”，不能遮蔽原型属性。
            return self
                .get(index as usize)
                .map(|v| PropertyDescriptor::data_descriptor(v.clone()));
        }
        self.properties.get(key).cloned()
    }

    fn property_set(
        &mut self,
        _heap: &mut Heap,
        key: PropertyKey,
        value: Value,
    ) -> Result<bool, PropertyError> {
        if self.header.is_frozen() {
            return Err(PropertyError::type_error("Cannot set property on frozen array"));
        }

        if key.is("length") {
            if !self.length_writable {
                return Err(PropertyError::type_error("Cannot assign to read-only property 'length'"));
            }
            // Adjust array length (with the usual ArrayLength validation).
            // `ArraySetLength` throws a *RangeError*; the `String` channel
            // would flatten it into a TypeError, so it travels prefixed.
            let n = value.to_number();
            let new_len = crate::builtins::validate_array_length(n)
                .map_err(crate::vm::property::PropertyError::from)?;
            if !self.resize_length(new_len) {
                return Err(PropertyError::type_error("Cannot assign to 'length': an index beyond it cannot be deleted"));
            }
            return Ok(true);
    }

        if let Some(index) = key.array_index() {
            self.set_element(index as usize, value).map_err(|err| match err {
                RuntimeError::RangeError(msg) => PropertyError::range_error(msg),
                RuntimeError::TypeError(msg) => PropertyError::type_error(msg),
                other => PropertyError::type_error(other.to_string()),
            })?;
            return Ok(true);
        }

        // 普通（非索引）属性
        if let Some(existing) = self.properties.get_mut(&key) {
            if existing.is_accessor_descriptor() {
                return Err(PropertyError::type_error("Cannot assign to accessor property"));
            }
            if !existing.writable {
                return Err(PropertyError::type_error("Cannot assign to read-only property"));
            }
            // `[[Set]]` 只改**值**，保留原描述符的属性 —— 以前这里插入一份
            // `data_descriptor`（三项都 true），于是
            // `Array.prototype.reduce = f` 之后 `reduce` 变成可枚举，
            // `8.12.5-3-b_1` 因此失败。
            existing.value = value;
            return Ok(true);
        }
        if !self.header.is_extensible() {
            return Err(PropertyError::type_error("Cannot add property to non-extensible array"));
        }
        self.properties
            .insert(key, PropertyDescriptor::data_descriptor(value));
        Ok(true)
    }

    /// `Object.defineProperty` on an array.
    ///
    /// Plain elements (default attributes) stay in the dense store; elements
    /// with non-default attributes or accessors get a full descriptor in the
    /// property table (keyed by the index string) so the attributes survive.
    fn define_property(
        &mut self,
        _heap: &mut Heap,
        key: PropertyKey,
        desc: PropertyDescriptor,
    ) -> Result<bool, PropertyError> {
        if self.header.is_frozen() {
            return Err(PropertyError::type_error("Cannot define property on frozen array"));
        }
        if key.is("length") {
            if desc.is_accessor_descriptor() {
                return Err(PropertyError::type_error("Cannot redefine property: length"));
            }
            if desc.configurable {
                return Err(PropertyError::type_error("Cannot redefine property: length is non-configurable"));
            }
            // length 的 enumerable 恒为 false，不能改成 true。
            if desc.enumerable {
                return Err(PropertyError::type_error(
                    "Cannot redefine property: length is non-enumerable",
                ));
            }
            // 非 writable 的 length 不能重新变回 writable。
            if !self.length_writable && desc.writable {
                return Err(PropertyError::type_error(
                    "Cannot redefine property: length is non-writable",
                ));
            }
            // 描述片段里没有 value 时沿用当前长度，而不是把 undefined
            // 当成 0 把数组截断。
            let n = if matches!(desc.value, Value::Undefined) {
                self.length as f64
            } else {
                desc.value.to_number()
            };
            // `validate_array_length` already builds the right error
            // (`RangeError`); the `String` channel of `define_property`
            // would flatten it into a TypeError, so it travels prefixed and
            // `RuntimeError::from` unpacks it.
            let new_len = crate::builtins::validate_array_length(n)
                .map_err(crate::vm::property::PropertyError::from)?;
            if !self.length_writable && new_len != self.length {
                return Err(PropertyError::type_error("Cannot redefine property: length is non-writable"));
            }
            // The *whole* descriptor takes effect even when the shrink fails
            // partway (ES 10.4.2.4 step 12.c): `Object.defineProperty(a,
            // "length", {value: 0, writable: false})` over a
            // non-configurable index leaves `length` clamped and read-only,
            // and then reports failure, which `[[DefineOwnProperty]]`
            // raises as a TypeError.
            self.length_writable = desc.writable;
            if !self.resize_length(new_len) {
                return Err(PropertyError::type_error("Cannot redefine property: length is beyond a non-configurable index"));
            }
            return Ok(true);
    }

        if let Some(index) = key.array_index() {
            let idx = index as usize;
            let current = self.property_get(&key);
            match current {
                Some(current) => validate_property_redefinition(&current, &desc)?,
                None if !self.header.is_extensible() => {
                    return Err(PropertyError::type_error("Cannot add property to non-extensible array"));
                }
                // ES 10.4.2.1: an index at or above `length` can only be
                // added while `length` itself is writable.
                None if idx >= self.length && !self.length_writable => {
                    return Err(PropertyError::type_error("Cannot add element to an array with a non-writable length"));
                }
                None => {}
            }
            self.elements.define(idx, desc);
            self.length = self.length.max(idx + 1);
            return Ok(true);
        }

        // 普通（非索引）属性
        let current = self.property_get(&key);
        match current {
            Some(current) => validate_property_redefinition(&current, &desc)?,
            None if !self.header.is_extensible() => {
                return Err(PropertyError::type_error("Cannot add property to non-extensible array"));
            }
            None => {}
        }
        self.properties.insert(key, desc);
        Ok(true)
    }

    fn property_delete(&mut self, _heap: &mut Heap, key: &PropertyKey) -> bool {
        if self.header.is_frozen() || self.header.is_sealed() {
            return false;
        }
        if key.is("length") {
            return false;
        }
        if let Some(index) = key.array_index() {
            let idx = index as usize;
            if self
                .elements
                .entry(idx)
                .is_some_and(|desc| !desc.configurable)
            {
                return false;
            }
            // 删除元素只留下洞，`length` 不变；描述符随索引一起消失。
            self.elements.delete(idx);
            return true;
        }
        if let Some(desc) = self.properties.get(key) {
            if !desc.configurable {
                return false;
            }
        }
        self.properties.remove(key);
        true
    }

    fn has_own_property(&self, key: &PropertyKey) -> bool {
        if key.is("length") {
            return true;
        }
        if let Some(index) = key.array_index() {
            return self.elements.has(index as usize);
        }
        self.properties.contains_key(key)
    }

    fn own_keys(&self) -> Vec<PropertyKey> {
        // `OrdinaryOwnPropertyKeys`: ascending indices, then `length`, then the
        // remaining string keys in creation order, then symbols.
        //
        // Indices come from two places — the dense slots and the property table
        // (sparse tail indices, accessor indices, non-default descriptors) — and
        // have to be merged *before* the string part, otherwise a sparse
        // `arr[1e9] = x` would report its index after the string keys.
        let mut index_keys: Vec<PropertyKey> = self
            .elements
            .index_keys()
            .into_iter()
            .map(PropertyKey::from_index)
            .collect();
        let rest: Vec<PropertyKey> = self
            .properties
            .keys()
            .into_iter()
            .filter(|key| key.array_index().is_none())
            .collect();
        index_keys.push(PropertyKey::well_known("length").expect("well-known name"));
        index_keys.extend(rest);
        index_keys
    }

    fn get_prototype(&self) -> Option<Gc<Object>> {
        self.header.prototype()
    }

    fn set_prototype(&mut self, proto: Option<Gc<Object>>) -> bool {
        // 头部的 `set_prototype` 自己会拒绝不可扩展 / 冻结对象（ES 10.1.2.1）。
        self.header.set_prototype(proto)
    }

    fn is_extensible(&self) -> bool {
        self.header.is_extensible()
    }

    fn prevent_extensions(&mut self) {
        self.header.prevent_extensions();
    }

    fn is_frozen(&self) -> bool {
        is_frozen_desc_set(self)
    }

    fn freeze(&mut self) {
        self.header.freeze();
        for desc in self.properties.values.values_mut() {
            desc.configurable = false;
            if desc.is_data_descriptor() {
                desc.writable = false;
            }
        }
        self.elements.freeze_all();
        self.length_writable = false;
    }

    fn is_sealed(&self) -> bool {
        is_sealed_desc_set(self)
    }

    fn seal(&mut self) {
        self.header.seal();
        for desc in self.properties.values.values_mut() {
            desc.configurable = false;
        }
        // 密封覆盖索引元素：仍可写，但不可删除，且 `length` 不能越过它们收缩。
        self.elements.seal_all();
    }

    fn type_of(&self) -> &'static str {
        "object"
    }

    fn class_name(&self) -> &'static str {
        // `arguments` 借 `ArrayObject` 承载，但它的类名不是 Array。
        if self.is_arguments { "Arguments" } else { "Array" }
    }

    fn to_primitive(&self, _hint: &str) -> Result<Value, String> {
        // Array ToPrimitive:
        // 1. valueOf() returns the array itself (not primitive)
        // 2. toString() joins elements with comma
        // For hint "default" (used by ==), we go directly to toString behavior
        Ok(Value::string(&self.join_elements()))
    }
}

impl Default for ArrayObject {
    fn default() -> Self {
        Self::new()
    }
}

// ─────────────────────────────────────────────────────────
// Helper: create Value::Object from concrete types
// ─────────────────────────────────────────────────────────

/// Create a `Value::Object` wrapping an OrdinaryObject
pub fn new_ordinary_object(heap: &mut Heap) -> Value {
    Value::Object(heap.alloc(Object::Ordinary(OrdinaryObject::new())))
}

/// Create a `Value::Object` wrapping an OrdinaryObject with a prototype
pub fn new_ordinary_object_with_prototype(heap: &mut Heap, proto: Gc<Object>) -> Value {
    Value::Object(heap.alloc(Object::Ordinary(OrdinaryObject::with_prototype(proto))))
}

/// Create a `Value::Object` wrapping an ArrayObject
pub fn new_array_object(heap: &mut Heap) -> Value {
    Value::Object(heap.alloc(Object::Array(ArrayObject::new())))
}

/// Create a `Value::Object` wrapping an ArrayObject from a Vec
pub fn new_array_object_from_vec(heap: &mut Heap, vec: Vec<Value>) -> Value {
    Value::Object(heap.alloc(Object::Array(ArrayObject::from_vec(vec))))
}

// ─────────────────────────────────────────────────────────
// FunctionObject — user-defined bytecode function wrapper with properties
// ─────────────────────────────────────────────────────────

/// Wrapper for user-defined bytecode functions that need properties
/// (e.g., class constructors that need a `.prototype` property).
/// Stored as `Value::Object` with `ObjectKind::Function`.
/// When `CallEx` encounters this, it extracts the `func_id` and jumps to it.
/// 属性（含头部）委托给 [`OrdinaryObject`]：函数对象因此和 `{}`、`new Date()`
/// 一样走 shape 槽位，只有函数特有的内部槽（`func_id` / 捕获环境）留在这里。
/// 这样 `length` / `name` / `prototype` 这些非默认描述符由同一套
/// `attrs` + 字典降级逻辑保管，不再为每个变体抄一份属性表实现。
#[derive(Debug)]
pub struct FunctionObject {
    pub func_id: u32,
    pub name: String,
    base: OrdinaryObject,
    /// For arrow functions: captured `this` value
    pub captured_this: Option<Value>,
    /// For arrow functions: the enclosing frame's `new.target` at creation
    /// time. Arrows have no `[[Construct]]`, so `new.target` inside an arrow
    /// must resolve to the constructor that created the enclosing frame.
    pub captured_new_target: Option<Value>,
    /// Captured outer variables as (name, **cell**) pairs. The cell — not a
    /// value snapshot — is what makes the binding shared between the defining
    /// frame and this function (see [`crate::vm::EnvCell`]).
    pub captured_vars: Vec<(u32, crate::vm::EnvCell)>,
}

impl FunctionObject {
    pub fn new(func_id: u32, name: &str) -> Self {
        Self {
            func_id,
            name: name.to_string(),
            base: function_base(),
            captured_this: None,
            captured_new_target: None,
            captured_vars: Vec::new(),
        }
    }

    /// Create an arrow function object with captured `this` and optional captured vars
    pub fn new_arrow(
        func_id: u32,
        name: &str,
        captured_this: Value,
        captured_vars: Vec<(u32, crate::vm::EnvCell)>,
    ) -> Self {
        Self {
            func_id,
            name: name.to_string(),
            base: function_base(),
            captured_this: Some(captured_this),
            captured_new_target: None,
            captured_vars,
        }
    }
}

/// `[[Prototype]]` every function object starts with (ES `FunctionCreate` step 1:
/// `%Function.prototype%`) — arrows included: they have no own `prototype`
/// *property*, but they still inherit `call` / `bind` / `toString` /
/// `@@hasInstance` from the prototype.
///
/// Leaving it empty is not a small blemish: an arrow function used as a computed
/// property key (`c[() => {}]`) or converted to a string had no `toString` to
/// reach at all, so `ToPropertyKey` failed with "cannot convert object to
/// primitive value".
fn function_base() -> OrdinaryObject {
    // `Heap::alloc` injects `Function.prototype` from the heap's realm.
    OrdinaryObject::new()
}

// 函数对象只保留 `func_id` / 捕获环境这些内部槽；`length` / `name` /
// `prototype` 和类静态成员都是普通自有属性，统一走 shape 槽位 / attrs / 字典。
delegate_js_object!(FunctionObject, base, ObjectKind::Function, "Function", "function");

/// Create a `Value::Object` wrapping a FunctionObject with a prototype property
///
/// A normal function owns `length`, `name` and `prototype` own properties, in
/// that order (ES 9.2.3 / 9.2.4 / 10.2.5). Its `prototype` object's
/// `[[Prototype]]` is `Object.prototype` and it links back through
/// `constructor`. The back-reference is stored as a bare `Value::Function(id)`
/// rather than as the boxed function object, so that no `Rc` cycle is created
/// (the value compares equal to the boxed form and is boxed on demand by
/// property access).
pub fn new_function_object(
    heap: &mut Heap,
    func_id: u32,
    name: &str,
    arity: usize,
    is_method: bool,
    is_generator: bool,
) -> Value {
    let func_obj = FunctionObject::new(func_id, name);
    let obj_ref: Gc<Object> = heap.alloc(Object::Function(func_obj));

    /// `{ writable: false, enumerable: false, configurable: true }`
    fn fn_meta(value: Value) -> PropertyDescriptor {
        PropertyDescriptor {
            value,
            writable: false,
            enumerable: false,
            configurable: true,
            getter: None,
            setter: None,
        }
    }

    obj_ref.borrow_mut().define_property(
        heap,
        crate::vm::property::PropertyKey::well_known("length").expect("well-known name"),
        fn_meta(Value::Number(arity as f64)),
    )
    .ok();
    obj_ref.borrow_mut().define_property(
        heap,
        crate::vm::property::PropertyKey::well_known("name").expect("well-known name"),
        fn_meta(Value::string(name)),
    )
    .ok();

    // `F.prototype` inherits from `Object.prototype` (ES 9.2.3 step 4).
    let proto_obj = match crate::builtins::wrapper_prototype(heap, "Object") {
        Some(object_proto) => new_ordinary_object_with_prototype(heap, object_proto),
        None => new_ordinary_object(heap),
    };

    if is_generator {
        for (target, tag) in [(&obj_ref, "GeneratorFunction")] {
            let tag_key = crate::builtins::to_string_tag_symbol_key();
            let _ = target.borrow_mut().define_property(
                heap,
                tag_key,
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
    }

    if !is_method && let Value::Object(ref proto_ref) = proto_obj {
        // ES 25.2.4.2：generator 的 `prototype` 是普通空对象，没有 constructor。
        if is_generator {
            let tag_key = crate::builtins::to_string_tag_symbol_key();
            let _ = proto_ref.borrow_mut().define_property(
                heap,
                tag_key,
                PropertyDescriptor {
                    value: Value::string("Generator"),
                    writable: false,
                    enumerable: false,
                    configurable: true,
                    getter: None,
                    setter: None,
                },
            );
        }
        if !is_generator {
            proto_ref.borrow_mut().define_property(
                heap,
                crate::vm::property::PropertyKey::well_known("constructor").expect("well-known name"),
                PropertyDescriptor {
                    value: Value::Object(obj_ref),
                    writable: true,
                    enumerable: false,
                    configurable: true,
                    getter: None,
                    setter: None,
                },
            )
            .ok();
        }

        // `F.prototype` itself — writable, non-enumerable, non-configurable.
        obj_ref
            .borrow_mut()
            .define_property(
                heap,
                crate::vm::property::PropertyKey::well_known("prototype")
                    .expect("well-known name"),
                PropertyDescriptor {
                    value: proto_obj.clone(),
                    writable: true,
                    enumerable: false,
                    configurable: false,
                    getter: None,
                    setter: None,
                },
            )
            .ok();
    }

    Value::Object(obj_ref)
}

/// Create a `Value::Object` wrapping an Arrow FunctionObject with captured `this`, the enclosing
/// frame's `new.target`, and captured vars.
///
/// An arrow is not a constructor: it owns `length` and `name` but has no
/// `prototype` property (ES 9.2.3 applies only to non-arrow functions).
pub fn new_arrow_function_object(
    heap: &mut Heap,
    func_id: u32,
    name: &str,
    arity: usize,
    captured_this: Value,
    captured_new_target: Value,
    captured_vars: Vec<(u32, crate::vm::EnvCell)>,
) -> Value {
    let mut func_obj = FunctionObject::new_arrow(func_id, name, captured_this, captured_vars);
    func_obj.captured_new_target = Some(captured_new_target);
    let obj_ref: Gc<Object> = heap.alloc(Object::Function(func_obj));

    let mut borrowed = obj_ref.borrow_mut();
    borrowed
        .define_property(
            heap,
            PropertyKey::well_known("length").expect("well-known name"),
            function_metadata_descriptor(Value::Number(arity as f64)),
        )
        .ok();
    borrowed
        .define_property(
            heap,
            PropertyKey::well_known("name").expect("well-known name"),
            function_metadata_descriptor(Value::string(name)),
        )
        .ok();
    drop(borrowed);

    Value::Object(obj_ref)
}
// ─────────────────────────────────────────────────────────
// NativeFunctionObject — built-in function wrapper
// ─────────────────────────────────────────────────────────

/// Wrapper for built-in native functions (constructors and static methods).
/// Stored as `Value::Object` in the global environment.
/// When `CallEx` encounters this, it dispatches to the appropriate Rust handler.
///
/// Native functions still carry **own properties**: `Object.prototype`,
/// `Error.prototype`, `Array.isArray`, … are all ordinary properties hung off
/// the constructor. They used to be dropped on the floor, which made
/// `Object.prototype.toString.call(x)` (and most of `assert.js`) throw.
#[derive(Debug)]
pub struct NativeFunctionObject {
    pub name: String,
    /// 自有属性（`length` / `name` / `prototype` / 静态方法…）与头部标志全部
    /// 委托给 [`OrdinaryObject`]：内建函数对象在 `[[DefineOwnProperty]]` 眼里就是
    /// 普通对象。
    ///
    /// 以前它自带 `ObjectHeader` + `PropertyTable` 并手写 15 个 `JSObject` 方法，
    /// 其中 `property_set` 无条件覆盖成默认数据描述符 —— `Array.isArray.length = 9`
    /// 能把 arity 的只读位冲掉（`FunctionObject` 在 1B 第七片修过同一个 bug）。
    base: OrdinaryObject,
    /// 是否有 `[[Construct]]`（ES 9.1.13）。
    ///
    /// 内建函数里**只有构造器**可构造：`new Math.max()`、`new (f.call)()`、
    /// `new Symbol()` 都必须抛 TypeError，而 `not-a-constructor.js` 在每个内建
    /// 目录里都有一份。默认 false，构造器注册时（`link_constructor_prototype`
    /// 与 `Proxy`）显式标 true —— 反过来做（默认可构造、逐个禁）会漏。
    constructible: bool,
    /// 这个内建的**完整 spec**（见 [`crate::vm::native::NativeSpec`]）。
    spec: crate::vm::native::NativeSpec,
}

impl NativeFunctionObject {
    pub(crate) fn new(name: &str, entry: crate::vm::native::NativeEntry) -> Self {
        // Every built-in function object inherits from `Function.prototype`
        // (ES 17); the function's own `prototype` property is an ordinary own
        // property installed separately (`link_constructor_prototype`).
        let mut obj = Self {
            name: name.to_string(),
            // `Heap::alloc` injects `Function.prototype` from the heap's realm.
            base: OrdinaryObject::new(),
            constructible: false,
            spec: crate::vm::native::NativeSpec::new(entry),
        };
        obj.install_metadata();
        obj
    }

    /// 这个内建的调用实现（创建时已确定，不再有回退）。
    pub(crate) fn spec(&self) -> crate::vm::native::NativeSpec {
        self.spec
    }

    /// 钉住构造身份；与 `constructible` 标志一起由构造器注册点设置。
    pub(crate) fn set_construct(&mut self, construct: crate::vm::native::NativeConstruct) {
        self.spec.construct = construct;
    }

    pub(crate) fn with_construct(mut self, construct: crate::vm::native::NativeConstruct) -> Self {
        self.spec.construct = construct;
        self
    }

    /// `[[Construct]]` 是否存在。
    pub fn is_constructible(&self) -> bool {
        self.constructible
    }

    /// 标记这是不是一个构造器。
    ///
    /// 只在构造器注册点调用：`Builtins::link_constructor_prototype`（20 处）
    /// 与 `Proxy` 的构造器（它没有 `prototype` 属性，不走那个函数）。
    pub fn set_constructible(&mut self, constructible: bool) {
        self.constructible = constructible;
    }

    /// Install the standard `length` / `name` own properties (ES 10.2.9/10.2.10):
    /// non-writable, non-enumerable, configurable.
    ///
    /// `length` comes from the built-in arity table. `name` is derived from the
    /// dispatch name, which is *not* the same string: the synthetic
    /// `__proto_method__` prefix and the `Owner.` prefix used for static-method
    /// dispatch are stripped (`Object.keys.name` is `"keys"`, not
    /// `"Object.keys"`), while `self.name` keeps the dispatch name intact.
    fn install_metadata(&mut self) {
        let display = if self.name == crate::builtins::FUNCTION_PROTO_NATIVE {
            // ES 19.2.3：`Function.prototype.name` 是空字符串。
            String::new()
        } else if self.name == crate::builtins::FUNCTION_HAS_INSTANCE_NATIVE {
            // ES 20.2.3.6：`Function.prototype[@@hasInstance].name`。
            "[Symbol.hasInstance]".to_string()
        } else if let Some(idx) = self.name.find(".prototype.") {
            // 带归属的原型方法（`"String.prototype.slice"`）：函数对象的 `name`
            // 是属性键本身（ES 21.1.3.x），不是带归属的分派名。
            self.name[idx + ".prototype.".len()..].to_string()
        } else if let Some(method) = self.name.strip_prefix(crate::builtins::PROTO_METHOD_PREFIX) {
            method.to_string()
        } else if let Some(method) = self.name.strip_prefix(crate::builtins::MAP_METHOD_PREFIX) {
            method.to_string()
        } else if let Some(method) = self.name.strip_prefix(crate::builtins::SET_METHOD_PREFIX) {
            method.to_string()
        } else if let Some(method) = self.name.strip_prefix(crate::builtins::WEAKMAP_METHOD_PREFIX) {
            method.to_string()
        } else if let Some(method) = self.name.strip_prefix(crate::builtins::WEAKSET_METHOD_PREFIX) {
            method.to_string()
        } else if self.name == crate::builtins::MAP_SIZE_NATIVE
            || self.name == crate::builtins::SET_SIZE_NATIVE
        {
            // `Map.prototype.size` / `Set.prototype.size` are accessors, so
            // their function objects are named like one: "get size".
            "get size".to_string()
        } else if self.name == crate::builtins::MAP_SPECIES_NATIVE
            || self.name == crate::builtins::SET_SPECIES_NATIVE
            || self.name == crate::builtins::PROMISE_SPECIES_NATIVE
            // `%TypedArray%[Symbol.species]` 的取值器同样叫 "get [Symbol.species]"
            // （22.2.2.4 —— `built-ins/TypedArray/Symbol.species/name.js` 断言它）。
            || self.name == crate::builtins::typedarray::TA_SPECIES_NATIVE
        {
            "get [Symbol.species]".to_string()
        } else if self.name == crate::vm::iterator::ITERATOR_NATIVE_NAME {
            // `Array.prototype[Symbol.iterator].name` is "[Symbol.iterator]".
            "[Symbol.iterator]".to_string()
        } else if self.name == crate::builtins::ARRAY_SPECIES_NATIVE {
            // `Array[Symbol.species]`'s getter is named like any other accessor.
            "get [Symbol.species]".to_string()
        } else if self.name.starts_with("__promise_") {
            // 引擎内部的 Promise 闭包（resolve/reject、capability executor、
            // 每元素处理器、finally 包装）。规范里它们都是**匿名**内建函数：
            // `name` 是空字符串，`length` 见 `builtin_arity`
            // （`all/resolve-element-function-name.js`、`executor-function-name.js`）。
            String::new()
        } else {
            self.name
                .rsplit('.')
                .next()
                .unwrap_or(&self.name)
                .to_string()
        };
        // 顺序与 ES 一致：先 `length` 后 `name`（`own_keys` 按安装顺序给出）。
        self.base.install_descriptors([
            (
                PropertyKey::well_known("length").expect("well-known name"),
                function_metadata_descriptor(Value::Number(
                    crate::builtins::builtin_arity(&self.name) as f64,
                )),
            ),
            (
                PropertyKey::well_known("name").expect("well-known name"),
                function_metadata_descriptor(Value::string(&display)),
            ),
        ]);
    }

    /// Overwrite the `length` own property (used where the arity table cannot
    /// tell two same-named built-ins apart).
    pub fn set_length(&mut self, length: usize) {
        self.base.install_descriptors([(
            PropertyKey::well_known("length").expect("well-known name"),
            function_metadata_descriptor(Value::Number(length as f64)),
        )]);
    }
}

/// `{ writable: false, enumerable: false, configurable: true }` — the attribute
/// set shared by `Function.length` / `Function.name`.
pub(crate) fn function_metadata_descriptor(value: Value) -> PropertyDescriptor {
    PropertyDescriptor {
        value,
        writable: false,
        enumerable: false,
        configurable: true,
        getter: None,
        setter: None,
    }
}

delegate_js_object!(NativeFunctionObject, base, ObjectKind::NativeFunction, "Function", "function");

// ─────────────────────────────────────────────────────────
// PrimitiveWrapperObject — boxing wrapper (`Object(value)`, ToObject)
// ─────────────────────────────────────────────────────────

/// Object wrapper around a primitive value (ES `ToObject`).
///
/// `Object(1.1)`, `Object("ab")`, `Object(true)` and `Object(sym)` return an
/// object whose prototype is `Number.prototype` / `String.prototype` / … and
/// which converts back to the wrapped primitive (`obj == 1.1`, stringification,
/// arithmetic). String wrappers additionally expose the synthesized index keys
/// and `length` of the wrapped string.
/// 自有属性（含头部）委托给 [`OrdinaryObject`]，走 shape 槽位 / `attrs` / 字典降级；
/// 只有 String 包装的**虚拟**属性（`length` 与规范索引）留在这里 —— 值由被包装的
/// 字符串决定，不占槽位，且按 ES 10.4.3 不可写、不可配置。
#[derive(Debug)]
pub struct PrimitiveWrapperObject {
    base: OrdinaryObject,
    primitive: Value,
}

impl PrimitiveWrapperObject {
    pub fn primitive(&self) -> Value {
        self.primitive.clone()
    }

    pub fn new(primitive: Value, prototype: Option<Gc<Object>>) -> Self {
        let mut base = OrdinaryObject::new();
        if let Some(proto) = prototype {
            base.set_prototype(Some(proto));
        }
        Self { primitive, base }
    }

    /// The wrapped primitive — `[[StringData]]` / `[[NumberData]]` / … .
    ///
    /// Needed by the `RequireString(this)` prologue of
    /// `String.prototype.{toString,valueOf}` (ES 21.1.3.26/27), which accept a
    /// String *object* but must reject a Number/Bool wrapper.
    pub fn wrapped(&self) -> &Value {
        &self.primitive
    }

    /// `String.prototype.length` 的口径：**UTF-16 码元**（不是码点）。
    fn string_len(&self) -> usize {
        match &self.primitive {
            Value::String(s) => crate::vm::utf16::length(s),
            _ => 0,
        }
    }

    /// String 包装对象的虚拟自有属性。写进形状只会让 `own_keys` 出现重复键，
    /// 也表达不了"字符串不可变"这件事。
    fn virtual_property(&self, key: &PropertyKey) -> Option<PropertyDescriptor> {
        let Value::String(s) = &self.primitive else {
            return None;
        };
        if key.is("length") {
            return Some(PropertyDescriptor {
                value: Value::Number(crate::vm::utf16::length(s) as f64),
                writable: false,
                enumerable: false,
                configurable: false,
                getter: None,
                setter: None,
            });
        }
        let idx = key.array_index()?;
        s.encode_utf16()
            .nth(idx as usize)
            .map(|unit| PropertyDescriptor {
                value: Value::string(&crate::vm::utf16::from_units(&[unit])),
                writable: false,
                enumerable: true,
                configurable: false,
                getter: None,
                setter: None,
            })
    }

    /// 赋值 / 删除要拦住的键：ES 对 String exotic 的**所有**规范索引都拒绝写，
    /// 不只是字符串长度内的那些（与委托前的口径一致）。
    fn is_virtual_key(&self, key: &PropertyKey) -> bool {
        let Value::String(text) = &self.primitive else {
            return false;
        };
        if key.is("length") {
            return true;
        }
        // 只有落在被包装字符串范围内的索引才是虚拟只读属性；
        // `str[5] = "de"`（超出长度）必须能创建普通可写自有属性。
        let len = text.chars().count();
        key.array_index().is_some_and(|i| (i as usize) < len)
    }
}

impl JSObject for PrimitiveWrapperObject {
    fn kind(&self) -> ObjectKind {
        match &self.primitive {
            Value::String(_) => ObjectKind::String,
            Value::Number(_) => ObjectKind::Number,
            Value::Bool(_) => ObjectKind::Boolean,
            Value::Symbol(_) => ObjectKind::Symbol,
            _ => ObjectKind::Ordinary,
        }
    }


    fn property_get(&self, key: &PropertyKey) -> Option<PropertyDescriptor> {
        self.virtual_property(key)
            .or_else(|| self.base.property_get(key))
    }

    fn property_set(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        value: Value,
    ) -> Result<bool, PropertyError> {
        if self.is_virtual_key(&key) {
            return Err(PropertyError::type_error("Cannot assign to read-only property of a String wrapper"));
        }
        // 普通自有属性走共享存储：只读 / accessor / frozen / extensible 由同一套
        // 规则判定（旧实现无条件覆盖成默认描述符，会把属性位冲掉）。
        self.base.property_set(heap, key, value)
    }

    fn define_property(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        desc: PropertyDescriptor,
    ) -> Result<bool, PropertyError> {
        // 虚拟键是 non-configurable：先按现有描述符校验；即便校验通过也不能写进
        // base —— 旧实现把它塞进属性表，`own_keys` 会出现重复的索引键。
        if let Some(current) = self.virtual_property(&key) {
            validate_property_redefinition(&current, &desc)?;
            return Ok(true);
        }
        self.base.define_property(heap, key, desc)
    }

    fn property_delete(&mut self, heap: &mut Heap, key: &PropertyKey) -> bool {
        if self.is_virtual_key(key) {
            return false;
        }
        // 删除会降级成字典模式，且 configurable / frozen 也由共享实现判定。
        self.base.property_delete(heap, key)
    }

    fn has_own_property(&self, key: &PropertyKey) -> bool {
        if matches!(self.primitive, Value::String(_)) {
            if key.is("length") {
                return true;
            }
            if let Some(idx) = key.array_index() {
                return (idx as usize) < self.string_len();
            }
        }
        self.base.has_own_property(key)
    }

    fn own_keys(&self) -> Vec<PropertyKey> {
        let mut keys: Vec<PropertyKey> = Vec::new();
        if let Value::String(s) = &self.primitive {
            // 索引键是 **UTF-16 码元**（ES 10.4.3 的 String exotic），必须与
            // `virtual_property` / `has_property` 的口径一致。`chars().count()`
            // 是码点数：`new String("😀")` 会因此少报一个索引键
            // （`Reflect.ownKeys` 有 "0" 没有 "1"，而 `hasOwnProperty("1")` 是 true）。
            for i in 0..crate::vm::utf16::length(s) {
                // 索引键用 `Index`（与读路径的 `Index` 同一个键）。
                keys.push(PropertyKey::from_index(i as u32));
            }
        }
        let wraps_string = matches!(self.primitive, Value::String(_));
        let base_keys = self.base.own_keys();
        if wraps_string {
            // String exotic 的 OrdinaryOwnPropertyKeys：所有数组索引（含
            // 后来添加的 str[5]）排在最前，接着是 length，最后是其余字符串键。
            for key in base_keys.iter().filter(|k| k.array_index().is_some()) {
                if !keys.contains(key) {
                    keys.push(key.clone());
                }
            }
            keys.push(PropertyKey::well_known("length").expect("well-known name"));
            for key in base_keys.iter().filter(|k| {
                k.array_index().is_none() && !k.is("length")
            }) {
                keys.push(key.clone());
            }
        } else {
            keys.extend(base_keys);
        }
        keys
    }

    fn get_prototype(&self) -> Option<Gc<Object>> {
        self.base.get_prototype()
    }

    fn set_prototype(&mut self, proto: Option<Gc<Object>>) -> bool {
        self.base.set_prototype(proto)
    }

    fn is_extensible(&self) -> bool {
        self.base.is_extensible()
    }

    fn prevent_extensions(&mut self) {
        self.base.prevent_extensions();
    }

    // 冻结/密封的**判定**仍走 `own_keys()` + `property_get()`（含虚拟属性），
    // `base.is_frozen()` 只看得到形状里的键。
    fn is_frozen(&self) -> bool {
        is_frozen_desc_set(self)
    }

    fn freeze(&mut self) {
        self.base.freeze();
    }

    fn is_sealed(&self) -> bool {
        is_sealed_desc_set(self)
    }

    fn seal(&mut self) {
        self.base.seal();
    }

    fn class_name(&self) -> &'static str {
        match &self.primitive {
            Value::String(_) => "String",
            Value::Number(_) => "Number",
            Value::Bool(_) => "Boolean",
            Value::Symbol(_) => "Symbol",
            _ => "Object",
        }
    }

    fn to_primitive(&self, _hint: &str) -> Result<Value, String> {
        Ok(self.primitive.clone())
    }
}

// ─────────────────────────────────────────────────────────
// MapObject — `Map` instances (ES 23.1)
// ─────────────────────────────────────────────────────────

/// ES `SameValueZero` (7.2.10): like `SameValue` but `-0` and `+0` are one key.
///
/// `NaN` is *also* a single key, which is the whole reason a `Map` cannot be
/// backed by a `HashMap`: `Hash` on `f64` disagrees with `SameValueZero` for
/// both `-0` and `NaN`, and it would lose the insertion order anyway.
pub fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if x.is_nan() && y.is_nan() {
                true
            } else {
                x == y
            }
        }
        _ => a.strict_eq(b),
    }
}

/// Normalise a key the way `Map` does: `-0` becomes `+0` (ES 23.1.3.9 step 5),
/// everything else is stored as given.
fn map_key(key: Value) -> Value {
    match key {
        Value::Number(n) if n == 0.0 => Value::Number(0.0),
        other => other,
    }
}

/// An ES6 `Map`: entries in insertion order, looked up by `SameValueZero`.
///
/// Deleted entries become tombstones (`None`) instead of being spliced out of
/// the vector, because Map iterators are *live*: an index-based iterator would
/// start skipping entries as soon as an earlier one was deleted (the vector
/// shifts left). `clear` is the only operation that drops the tombstones.
#[derive(Debug)]
/// A `Date` instance: an ordinary object plus the `[[DateValue]]` internal slot
/// (ES 21.4.1.1) — milliseconds since the Unix epoch, `NaN` for *Invalid Date*.
///
/// The slot has to live on a dedicated type: `OrdinaryObject` has no internal
/// slots, and keeping it in a property would make it observable
/// (`Object.getOwnPropertyNames(new Date())` must be empty).
pub struct DateObject {
    /// `[[DateValue]]`: ms since epoch in UTC, `NaN` when invalid.
    pub time_value: f64,
    base: OrdinaryObject,
}

impl DateObject {
    pub fn new(time_value: f64, prototype: Option<Gc<Object>>) -> Self {
        let mut base = OrdinaryObject::with_class_name("Date");
        base.set_prototype(prototype);
        Self { time_value, base }
    }

    /// `[[DateValue]]` as an `i64` of milliseconds, or `None` when invalid.
    pub fn millis(&self) -> Option<i64> {
        if self.time_value.is_nan() {
            return None;
        }
        Some(self.time_value as i64)
    }
}

delegate_js_object!(DateObject, base, ObjectKind::Date, "Date");

/// A `RegExp` instance (ES 22.2): the source text, the flags, the mutable
/// `lastIndex`, and the compiled matcher.
///
/// The matcher is the `regex` crate's `Regex`, so the engine does not carry its
/// own pattern compiler. That buys the everyday patterns (`\d+`, `[a-z]*`,
/// alternation, groups) but not the JS-only constructs it cannot express —
/// lookaround and backreferences — which are reported as unsupported rather
/// than silently mismatching.
#[derive(Debug)]
pub struct RegExpObject {
    /// The pattern as written (`source`).
    pub source: String,
    pub flags: String,
    /// `lastIndex`: where a `g`/`y` search resumes. Only meaningful with those
    /// flags, but it is always readable.
    pub last_index: f64,
    /// `None` when the pattern could not be compiled.
    pub compiled: Option<regex::Regex>,
    base: OrdinaryObject,
}

impl RegExpObject {
    pub fn new(
        source: String,
        flags: String,
        prototype: Option<Gc<Object>>,
    ) -> Self {
        let mut base = OrdinaryObject::with_class_name("RegExp");
        base.set_prototype(prototype);
        let compiled = Self::compile(&source, &flags);
        Self {
            source,
            flags,
            last_index: 0.0,
            compiled,
            base,
        }
    }

    /// Translate the JS flags onto the Rust builder.
    fn compile(source: &str, flags: &str) -> Option<regex::Regex> {
        // JS 的 `\uXXXX` 与 Rust regex 的 `\u{XXXX}` 不同；test262 harness
        // 自己也用这种转义（nativeFunctionMatcher.js），不翻译会让校验器
        // 自己抛 TypeError。
        let mut translated = String::with_capacity(source.len());
        let chars: Vec<char> = source.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '\\'
                && i + 5 < chars.len()
                && chars[i + 1] == 'u'
                && chars[i + 2..i + 6].iter().all(|c| c.is_ascii_hexdigit())
            {
                let hex: String = chars[i + 2..i + 6].iter().collect();
                let value = u32::from_str_radix(&hex, 16).ok()?;
                translated.push_str(&format!("\\u{{{value:x}}}"));
                i += 6;
            } else {
                translated.push(chars[i]);
                i += 1;
            }
        }
        let mut builder = regex::RegexBuilder::new(&translated);
        builder
            .case_insensitive(flags.contains('i'))
            .multi_line(flags.contains('m'))
            .dot_matches_new_line(flags.contains('s'))
            // Without `u` a JS pattern is a sequence of UTF-16 code units; the
            // crate is Unicode-aware by default, so only `u` turns it on.
            .unicode(flags.contains('u'));
        builder.build().ok()
    }

    pub fn is_global(&self) -> bool {
        self.flags.contains('g')
    }

    pub fn is_sticky(&self) -> bool {
        self.flags.contains('y')
    }
}

impl JSObject for RegExpObject {
    fn kind(&self) -> ObjectKind {
        ObjectKind::RegExp
    }


    fn property_get(&self, key: &PropertyKey) -> Option<PropertyDescriptor> {
        // `lastIndex`, `source`, `flags` and the boolean flag reads are the
        // object's own state, not properties: `lastIndex` in particular has to
        // be writable *through* to the matcher, which a property copy of it
        // would not be.
        {
            let slot = if key.is("lastIndex") {
                Some((Value::Number(self.last_index), true))
            } else if key.is("source") {
                Some((Value::string(&self.source), false))
            } else if key.is("flags") {
                Some((Value::string(&self.flags), false))
            } else if key.is("global") {
                Some((Value::Bool(self.is_global()), false))
            } else if key.is("sticky") {
                Some((Value::Bool(self.is_sticky()), false))
            } else if key.is("ignoreCase") {
                Some((Value::Bool(self.flags.contains('i')), false))
            } else if key.is("multiline") {
                Some((Value::Bool(self.flags.contains('m')), false))
            } else if key.is("dotAll") {
                Some((Value::Bool(self.flags.contains('s')), false))
            } else if key.is("unicode") {
                Some((Value::Bool(self.flags.contains('u')), false))
            } else if key.is("hasIndices") {
                Some((Value::Bool(self.flags.contains('d')), false))
            } else {
                None
            };
            if let Some((value, writable)) = slot {
                return Some(PropertyDescriptor {
                    value,
                    writable,
                    // All of them are non-enumerable in ES, which is what keeps
                    // `Object.keys(/a/)` empty.
                    enumerable: false,
                    configurable: false,
                    getter: None,
                    setter: None,
                });
            }
        }
        self.base.property_get(key)
    }
    fn property_set(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        value: Value,
    ) -> Result<bool, PropertyError> {
        if key.is("lastIndex") {
            self.last_index = value.to_number();
            return Ok(true);
        }
        if ["source", "flags", "global", "sticky", "ignoreCase", "multiline", "dotAll", "unicode", "hasIndices"]
            .iter()
            .any(|name| key.is(name))
        {
            return Err(PropertyError::type_error("Cannot assign to read only property"));
        }
        self.base.property_set(heap, key, value)
    }
    fn define_property(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        descriptor: PropertyDescriptor,
    ) -> Result<bool, PropertyError> {
        self.base.define_property(heap, key, descriptor)
    }
    fn property_delete(&mut self, heap: &mut Heap, key: &PropertyKey) -> bool {
        self.base.property_delete(heap, key)
    }
    fn has_own_property(&self, key: &PropertyKey) -> bool {
        self.base.has_own_property(key)
    }
    fn own_keys(&self) -> Vec<PropertyKey> {
        self.base.own_keys()
    }
    fn get_prototype(&self) -> Option<Gc<Object>> {
        self.base.get_prototype()
    }
    fn set_prototype(&mut self, proto: Option<Gc<Object>>) -> bool {
        self.base.set_prototype(proto)
    }
    fn is_extensible(&self) -> bool {
        self.base.is_extensible()
    }
    fn prevent_extensions(&mut self) {
        self.base.prevent_extensions()
    }
    fn is_frozen(&self) -> bool {
        self.base.is_frozen()
    }
    fn freeze(&mut self) {
        self.base.freeze()
    }
    fn is_sealed(&self) -> bool {
        self.base.is_sealed()
    }
    fn seal(&mut self) {
        self.base.seal()
    }
    fn class_name(&self) -> &'static str {
        "RegExp"
    }
}

/// A promise's settlement state (ES 27.2.1.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromiseState {
    Pending,
    Fulfilled,
    Rejected,
}

/// One `then` reaction: the two handlers and the promise they settle when the
/// handler answers.
///
/// The target is a full `PromiseCapability` rather than a bare promise: ES
/// 27.2.2.1 step 3 creates it with `NewPromiseCapability(SpeciesConstructor(
/// promise, %Promise%))`, and steps 9-12 settle it through `[[Resolve]]` /
/// `[[Reject]]` — so a subclass with a custom constructor gets its own promise
/// back from `then`, and the constructor must be *called* (test262 counts it).
#[derive(Debug, Clone)]
pub struct PromiseReaction {
    pub on_fulfilled: Option<Value>,
    pub on_rejected: Option<Value>,
    pub capability: crate::vm::PromiseCapability,
}

/// A `Promise` instance: state, settled value, and the reactions waiting on it.
///
/// The engine has no real event loop — the only source of settlement is a job —
/// so the queue in `vm::mod` is drained after the script's top-level run, and
/// `await` drains it on the spot (see `Opcode::Await`).
#[derive(Debug)]
pub struct PromiseObject {
    /// Identity used by the VM's promise registry — `resolve` / `reject` carry
    /// it in their native name, and `then` needs it to find the target back.
    pub id: u64,
    pub state: PromiseState,
    /// The fulfilment value, or the rejection reason. `Undefined` while pending.
    pub value: Value,
    pub reactions: Vec<PromiseReaction>,
    base: OrdinaryObject,
}

impl PromiseObject {
    pub fn new(prototype: Option<Gc<Object>>, id: u64) -> Self {
        // ES：Promise 实例的 builtinTag 是 "Object"；"Promise" 来自原型上的
        // @@toStringTag（见 builtins::Builtins::register）。
        let mut base = OrdinaryObject::with_class_name("Object");
        base.set_prototype(prototype);
        Self {
            id,
            state: PromiseState::Pending,
            value: Value::Undefined,
            reactions: Vec::new(),
            base,
        }
    }

    pub fn is_pending(&self) -> bool {
        self.state == PromiseState::Pending
    }
}

delegate_js_object!(PromiseObject, base, ObjectKind::Promise, "Object");

/// The global object: an object whose properties *are* the script's globals.
///
/// The engine keeps globals in a `HashMap` on `State` rather than an object, so
/// `globalThis` is a view onto that map — the same `Rc` — instead of a second
/// copy that would need syncing on every write. (A script-level `let`/`const`
/// lives in the script's declarative record and is deliberately **not** here:
/// `globalThis.x` stays `undefined` for `let x`, per B21.)
#[derive(Debug)]
pub struct GlobalObject {
    /// `[[Prototype]]` is `Object.prototype`, which is what makes
    /// `globalThis.hasOwnProperty` and `Object.getPrototypeOf(globalThis)`
    /// behave — the globals map alone only answers *own* properties.
    header: ObjectHeader,
    store: Rc<RefCell<std::collections::HashMap<PropertyKey, PropertyDescriptor>>>,
}

impl GlobalObject {
    pub fn new(
        store: Rc<RefCell<std::collections::HashMap<PropertyKey, PropertyDescriptor>>>,
    ) -> Self {
        Self {
            store,
            header: ObjectHeader::new(),
        }
    }

    pub fn with_prototype(
        store: Rc<RefCell<std::collections::HashMap<PropertyKey, PropertyDescriptor>>>,
        prototype: Gc<Object>,
    ) -> Self {
        Self {
            store,
            header: ObjectHeader::with_prototype(prototype),
        }
    }

    fn data(value: Value) -> PropertyDescriptor {
        PropertyDescriptor {
            value,
            writable: true,
            enumerable: true,
            configurable: true,
            getter: None,
            setter: None,
        }
    }
}

impl JSObject for GlobalObject {
    fn kind(&self) -> ObjectKind {
        ObjectKind::Ordinary
    }


    fn property_get(&self, key: &PropertyKey) -> Option<PropertyDescriptor> {
        self.store.borrow().get(key).cloned()
    }

    /// ES `OrdinarySetWithOwnDescriptor` (10.1.9.2) on the globals map.
    fn property_set(
        &mut self,
        _heap: &mut Heap,
        key: PropertyKey,
        value: Value,
    ) -> Result<bool, PropertyError> {
        let mut store = self.store.borrow_mut();
        match store.get_mut(&key) {
            Some(existing) => {
                if existing.is_accessor_descriptor() {
                    return Err(PropertyError::type_error("Cannot assign to accessor property"));
                }
                if !existing.writable {
                    return Err(PropertyError::type_error("Cannot assign to read-only property"));
                }
                existing.value = value;
                Ok(true)
            }
            None => {
                if !self.header.is_extensible() {
                    return Err(PropertyError::type_error(
                        "Cannot add property to non-extensible object",
                    ));
                }
                store.insert(key, PropertyDescriptor::data_descriptor(value));
                Ok(true)
            }
        }
    }

    /// `[[DefineOwnProperty]]` (ES 10.1.6): an existing entry goes through the
    /// ordinary redefinition rules — a non-configurable one can only be
    /// redefined opaquely, and accessors are kept as accessors.
    fn define_property(
        &mut self,
        _heap: &mut Heap,
        key: PropertyKey,
        descriptor: PropertyDescriptor,
    ) -> Result<bool, PropertyError> {
        let mut store = self.store.borrow_mut();
        match store.get(&key) {
            Some(current) => validate_property_redefinition(current, &descriptor)?,
            None if !self.header.is_extensible() => {
                return Err(PropertyError::type_error(
                    "Cannot define property on non-extensible object",
                ));
            }
            None => {}
        }
        store.insert(key, descriptor);
        Ok(true)
    }

    fn property_delete(&mut self, _heap: &mut Heap, key: &PropertyKey) -> bool {
        let mut store = self.store.borrow_mut();
        match store.get(key) {
            Some(existing) if !existing.configurable => false,
            Some(_) => {
                store.remove(key);
                true
            }
            None => true,
        }
    }

    fn has_own_property(&self, key: &PropertyKey) -> bool {
        self.store.borrow().contains_key(key)
    }

    fn own_keys(&self) -> Vec<PropertyKey> {
        self.store.borrow().keys().copied().collect()
    }

    fn get_prototype(&self) -> Option<Gc<Object>> {
        self.header.prototype()
    }
    fn set_prototype(&mut self, proto: Option<Gc<Object>>) -> bool {
        self.header.set_prototype(proto)
    }
    fn is_extensible(&self) -> bool {
        self.header.is_extensible()
    }
    fn prevent_extensions(&mut self) {
        self.header.prevent_extensions();
    }
    fn is_frozen(&self) -> bool {
        self.header.is_frozen()
    }
    fn freeze(&mut self) {
        self.header.freeze();
        for desc in self.store.borrow_mut().values_mut() {
            desc.configurable = false;
            if desc.is_data_descriptor() {
                desc.writable = false;
            }
        }
    }
    fn is_sealed(&self) -> bool {
        self.header.is_sealed()
    }
    fn seal(&mut self) {
        self.header.seal();
        for desc in self.store.borrow_mut().values_mut() {
            desc.configurable = false;
        }
    }

    fn class_name(&self) -> &'static str {
        "global"
    }
}

/// An `ArrayBuffer` instance: the byte block itself (ES 25.1).
///
/// The bytes have to live behind a shared `Rc` because a TypedArray *view*
/// aliases them: `new Uint8Array(buf)` and `buf` see each other's writes.
#[derive(Debug)]
pub struct ArrayBufferObject {
    data: Vec<u8>,
    detached: bool,
    base: OrdinaryObject,
}

impl ArrayBufferObject {
    pub fn new(byte_length: usize, prototype: Option<Gc<Object>>) -> Self {
        let mut base = OrdinaryObject::with_class_name("ArrayBuffer");
        base.set_prototype(prototype);
        Self {
            data: vec![0u8; byte_length],
            detached: false,
            base,
        }
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    pub fn byte_length(&self) -> usize {
        // ES 25.1.4.3：detach 之后 `[[ArrayBufferByteLength]]` 是 0。
        if self.detached {
            0
        } else {
            self.data.len()
        }
    }

    pub fn is_detached(&self) -> bool {
        self.detached
    }

    /// test262 宿主 hook `$262.detachArrayBuffer(buf)`（ES 25.1.2.1 的内部
    /// `DetachArrayBuffer`）。字节本身不清空 —— 视图侧一律先查 `is_detached()`
    /// 再访问 `data_mut()`，清掉反而会让漏检的路径 panic 而不是抛 TypeError。
    pub fn detach(&mut self) {
        self.detached = true;
    }
}

delegate_js_object!(ArrayBufferObject, base, ObjectKind::ArrayBuffer, "ArrayBuffer");

/// Element type of a TypedArray (ES 23.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedArrayKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float32,
    Float64,
}

impl TypedArrayKind {
    pub fn bytes_per_element(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 => 8,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Int8 => "Int8Array",
            Self::Uint8 => "Uint8Array",
            Self::Uint8Clamped => "Uint8ClampedArray",
            Self::Int16 => "Int16Array",
            Self::Uint16 => "Uint16Array",
            Self::Int32 => "Int32Array",
            Self::Uint32 => "Uint32Array",
            Self::Float32 => "Float32Array",
            Self::Float64 => "Float64Array",
        }
    }

    /// Element `index` as a `Value`. The bytes are read little-endian, which is
    /// what every platform this engine targets uses.
    fn read(self, data: &[u8], index: usize) -> Value {
        let at = index * self.bytes_per_element();
        if at + self.bytes_per_element() > data.len() {
            return Value::Undefined;
        }
        let bytes = |n: usize| &data[at..at + n];
        let value: f64 = match self {
            Self::Int8 => bytes(1)[0] as i8 as f64,
            Self::Uint8 | Self::Uint8Clamped => bytes(1)[0] as f64,
            Self::Int16 => i16::from_le_bytes([bytes(2)[0], bytes(2)[1]]) as f64,
            Self::Uint16 => u16::from_le_bytes([bytes(2)[0], bytes(2)[1]]) as f64,
            Self::Int32 => i32::from_le_bytes([bytes(4)[0], bytes(4)[1], bytes(4)[2], bytes(4)[3]])
                as f64,
            Self::Uint32 => u32::from_le_bytes([
                bytes(4)[0],
                bytes(4)[1],
                bytes(4)[2],
                bytes(4)[3],
            ]) as f64,
            Self::Float32 => f32::from_le_bytes([
                bytes(4)[0],
                bytes(4)[1],
                bytes(4)[2],
                bytes(4)[3],
            ]) as f64,
            Self::Float64 => f64::from_le_bytes([
                bytes(8)[0],
                bytes(8)[1],
                bytes(8)[2],
                bytes(8)[3],
                bytes(8)[4],
                bytes(8)[5],
                bytes(8)[6],
                bytes(8)[7],
            ]),
        };
        Value::Number(value)
    }

    /// Store `value` (after ToNumber) at `index`, wrapping the way the element
    /// type does — clamping for `Uint8ClampedArray`, modulo for the rest.
    pub fn write(self, data: &mut [u8], index: usize, value: f64) {
        // Rust 的 float → int `as` 是饱和转换，ES 的 ToInt8/16/32 与
        // ToUint8/16/32 是模 2^n 回绕（NaN / ±Inf → 0）。
        fn modulo(value: f64, range: f64) -> f64 {
            if !value.is_finite() {
                return 0.0;
            }
            let r = value.trunc() % range;
            if r < 0.0 { r + range } else { r }
        }
        let size = self.bytes_per_element();
        let at = index * size;
        if at + size > data.len() {
            return;
        }
        let bytes = match self {
            Self::Int8 => (modulo(value, 256.0) as u8 as i8).to_le_bytes().to_vec(),
            Self::Uint8 => (modulo(value, 256.0) as u8).to_le_bytes().to_vec(),
            // Clamping rounds to nearest, ties away from zero (ES 25.1.1.5).
            Self::Uint8Clamped => {
                let clamped = if value.is_nan() || value <= 0.0 {
                    0.0
                } else if value >= 255.0 {
                    255.0
                } else {
                    let floor = value.floor();
                    if value - floor > 0.5 {
                        floor + 1.0
                    } else if value - floor == 0.5 && floor as i64 % 2 != 0 {
                        floor + 1.0
                    } else {
                        floor
                    }
                };
                (clamped as u8).to_le_bytes().to_vec()
            }
            Self::Int16 => (modulo(value, 65_536.0) as u16 as i16).to_le_bytes().to_vec(),
            Self::Uint16 => (modulo(value, 65_536.0) as u16).to_le_bytes().to_vec(),
            Self::Int32 => (modulo(value, 4_294_967_296.0) as u32 as i32).to_le_bytes().to_vec(),
            Self::Uint32 => (modulo(value, 4_294_967_296.0) as u32).to_le_bytes().to_vec(),
            Self::Float32 => (value as f32).to_le_bytes().to_vec(),
            Self::Float64 => value.to_le_bytes().to_vec(),
        };
        data[at..at + size].copy_from_slice(&bytes);
    }
}

/// A TypedArray instance: a *view* over an `ArrayBuffer` (ES 23.2).
///
/// The elements are not stored here. `property_get("0")` decodes them from the
/// buffer's bytes, which is what makes two views of one buffer alias — and what
/// keeps `Object.keys(new Uint8Array(2))` answering `["0", "1"]`.
#[derive(Debug)]
pub struct TypedArrayObject {
    pub kind: TypedArrayKind,
    /// `[[ViewedArrayBuffer]]`.
    pub buffer: Gc<Object>,
    /// `[[ByteOffset]]`.
    pub byte_offset: usize,
    /// `[[ArrayLength]]`.
    pub length: usize,
    base: OrdinaryObject,
}

impl TypedArrayObject {
    pub fn new(
        kind: TypedArrayKind,
        buffer: Gc<Object>,
        byte_offset: usize,
        length: usize,
        prototype: Option<Gc<Object>>,
    ) -> Self {
        let mut base = OrdinaryObject::with_class_name(kind.name());
        base.set_prototype(prototype);
        Self {
            kind,
            buffer,
            byte_offset,
            length,
            base,
        }
    }

    /// `true` when the buffer is gone: every element read then answers
    /// `undefined` and every write is dropped.
    pub fn is_detached(&self) -> bool {
        self.detached()
    }

    fn detached(&self) -> bool {
        match self.buffer.borrow().as_array_buffer() {
            Some(buf) => buf.is_detached(),
            None => true,
        }
    }

    /// Element `index`, or `undefined` when out of range.
    pub fn get_element(&self, index: usize) -> Value {
        if index >= self.length || self.detached() {
            return Value::Undefined;
        }
        let buffer = self.buffer.borrow();
        let Some(buf) = buffer.as_array_buffer() else {
            return Value::Undefined;
        };
        let data = buf.data();
        let start = self.byte_offset + index * self.kind.bytes_per_element();
        if start >= data.len() {
            return Value::Undefined;
        }
        self.kind.read(&data[start..], 0)
    }

    /// Store at `index`. An out-of-range or detached write is silently dropped,
    /// which is what an integer-indexed exotic property does.
    pub fn set_element(&mut self, index: usize, value: Value) {
        if index >= self.length || self.detached() {
            return;
        }
        let number = match value {
            Value::Number(n) => n,
            other => other.to_number(),
        };
        let mut buffer = self.buffer.borrow_mut();
        let Some(buf) = buffer.as_array_buffer_mut()
        else {
            return;
        };
        let start = self.byte_offset + index * self.kind.bytes_per_element();
        if start + self.kind.bytes_per_element() > buf.data().len() {
            return;
        }
        // `write` counts in *elements from the start of the slice*, so the
        // slice has to begin at this view's own offset within the buffer.
        self.kind.write(&mut buf.data_mut()[start..], 0, number);
    }

    /// Canonical integer key, as `[[Get]]` on an integer-indexed object sees it:
    /// `"0"`, `"1"`, … and *not* `"01"`, `"1.0"` or `"-0"`.
    ///
    /// 判定交给 `PropertyKey::array_index()`（唯一的索引定义），这里只做 `usize` 转换。
    fn canonical_index(key: &PropertyKey) -> Option<usize> {
        key.array_index().map(|index| index as usize)
    }
}

impl JSObject for TypedArrayObject {
    fn kind(&self) -> ObjectKind {
        ObjectKind::TypedArray
    }    fn property_get(&self, key: &PropertyKey) -> Option<PropertyDescriptor> {
        if let Some(index) = Self::canonical_index(key) {
            if index < self.length {
                return Some(PropertyDescriptor {
                    value: self.get_element(index),
                    writable: true,
                    enumerable: true,
                    configurable: true,
                    getter: None,
                    setter: None,
                });
            }
            return None;
        }
        self.base.property_get(key)
    }
    fn property_set(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        value: Value,
    ) -> Result<bool, PropertyError> {
        if let Some(index) = Self::canonical_index(&key) {
            // An index at or past `length` is not an element: the write is
            // dropped (ES 10.4.5.5 IntegerIndexedElementSet step 9).
            self.set_element(index, value);
            return Ok(index < self.length);
        }
        self.base.property_set(heap, key, value)
    }
    fn define_property(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        descriptor: PropertyDescriptor,
    ) -> Result<bool, PropertyError> {
        // An integer-indexed own property cannot be made non-writable or
        // non-configurable, and its value is stored as an element. Keeping the
        // *element* shape is what `JSON.stringify` and `Object.keys` rely on.
        if let Some(index) = Self::canonical_index(&key) {
            if index < self.length {
                // `value` is `Undefined` for an accessor descriptor, which
                // carries no value to store.
                if !descriptor.value.is_undefined() {
                    self.set_element(index, descriptor.value.clone());
                }
                return Ok(true);
            }
            return Ok(false);
        }
        self.base.define_property(heap, key, descriptor)
    }
    fn property_delete(&mut self, heap: &mut Heap, key: &PropertyKey) -> bool {
        if let Some(index) = Self::canonical_index(key) {
            // Elements cannot be deleted — only absent ones stay absent.
            return index >= self.length;
        }
        self.base.property_delete(heap, key)
    }
    fn has_own_property(&self, key: &PropertyKey) -> bool {
        if let Some(index) = Self::canonical_index(key) {
            return index < self.length;
        }
        self.base.has_own_property(key)
    }
    /// The indices, then whatever else the object holds: `Object.keys(new
    /// Uint8Array(2))` is `["0", "1"]`.
    fn own_keys(&self) -> Vec<PropertyKey> {
        let mut keys: Vec<PropertyKey> = (0..self.length)
            .map(|i| PropertyKey::from_index(i as u32))
            .collect();
        keys.extend(self.base.own_keys());
        keys
    }
    fn get_prototype(&self) -> Option<Gc<Object>> {
        self.base.get_prototype()
    }
    fn set_prototype(&mut self, proto: Option<Gc<Object>>) -> bool {
        self.base.set_prototype(proto)
    }
    fn is_extensible(&self) -> bool {
        self.base.is_extensible()
    }
    fn prevent_extensions(&mut self) {
        self.base.prevent_extensions()
    }
    fn is_frozen(&self) -> bool {
        self.base.is_frozen()
    }
    fn freeze(&mut self) {
        self.base.freeze()
    }
    fn is_sealed(&self) -> bool {
        self.base.is_sealed()
    }
    fn seal(&mut self) {
        self.base.seal()
    }
    fn class_name(&self) -> &'static str {
        self.kind.name()
    }
}

/// A `DataView` instance: a byte-addressable view over an `ArrayBuffer` (ES 25.3).
///
/// Unlike `TypedArrayObject` it has no elements of its own — every `getUint8(n)`
/// decodes *bytes* from the buffer at `byteOffset + n`, which is why it keeps only
/// the buffer reference plus the window (`byteOffset` / `byte_length`) carved out of
/// it at construction. The byte-level encoding lives in `builtins::typedarray`.
#[derive(Debug)]
pub struct DataViewObject {
    /// `[[ViewedArrayBuffer]]`.
    pub buffer: Gc<Object>,
    /// `[[ByteOffset]]` — where this view starts inside the buffer.
    pub byte_offset: usize,
    /// `[[ByteLength]]` — how many bytes this view spans.
    pub byte_length: usize,
    base: OrdinaryObject,
}

impl DataViewObject {
    pub fn new(
        buffer: Gc<Object>,
        byte_offset: usize,
        byte_length: usize,
        prototype: Option<Gc<Object>>,
    ) -> Self {
        let mut base = OrdinaryObject::with_class_name("DataView");
        base.set_prototype(prototype);
        Self {
            buffer,
            byte_offset,
            byte_length,
            base,
        }
    }

    /// `true` once the underlying `ArrayBuffer` has been detached: every access then
    /// throws a `TypeError` (ES 25.3.1.3-5, 25.3.3).
    pub fn is_detached(&self) -> bool {
        match self.buffer.borrow().as_array_buffer() {
            Some(buf) => buf.is_detached(),
            None => true,
        }
    }
}

delegate_js_object!(DataViewObject, base, ObjectKind::DataView, "DataView");

/// A `Proxy` instance: `[[ProxyTarget]]` plus `[[ProxyHandler]]` (ES 10.5).
///
/// Every operation on it *defaults to* the same operation on the target — that
/// is what an empty handler means ("no trap: forward"). Which is why this type's
/// object-layer methods simply delegate: they cannot call JavaScript, so the
/// traps that need to (`get`, `set`, `has`, `deleteProperty`, `apply`,
/// `construct`) are dispatched by the VM before it ever reaches here.
#[derive(Debug)]
pub struct ProxyObject {
    pub target: Value,
    pub handler: Value,
    /// `true` once revoked: every operation then throws a TypeError.
    pub revoked: bool,
    base: OrdinaryObject,
}

impl ProxyObject {
    pub fn new(
        target: Value,
        handler: Value,
        prototype: Option<Gc<Object>>,
    ) -> Self {
        let mut base = OrdinaryObject::with_class_name("Proxy");
        base.set_prototype(prototype);
        Self {
            target,
            handler,
            revoked: false,
            base,
        }
    }

    /// The target as an object, if it still is one.
    fn target_object(&self) -> Option<Gc<Object>> {
        match &self.target {
            Value::Object(obj_ref) => Some(*obj_ref),
            _ => None,
        }
    }
}

impl JSObject for ProxyObject {
    fn kind(&self) -> ObjectKind {
        ObjectKind::Proxy
    }
    fn type_of(&self) -> &'static str {
        // `typeof` follows the target: a proxy of a function is callable, so it
        // answers "function" (ES 10.5.12). Revocation does not change it —
        // `typeof` never throws.
        if self.target.is_callable() {
            "function"
        } else {
            "object"
        }
    }    fn property_get(&self, key: &PropertyKey) -> Option<PropertyDescriptor> {
        if self.revoked {
            return None;
        }
        self.target_object()?.borrow().property_get(key)
    }
    fn property_set(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        value: Value,
    ) -> Result<bool, PropertyError> {
        if self.revoked {
            return Ok(false);
        }
        match self.target_object() {
            Some(target) => target.borrow_mut().property_set(heap, key, value),
            None => Ok(false),
        }
    }
    fn define_property(
        &mut self,
        heap: &mut Heap,
        key: PropertyKey,
        descriptor: PropertyDescriptor,
    ) -> Result<bool, PropertyError> {
        if self.revoked {
            return Ok(false);
        }
        match self.target_object() {
            Some(target) => target.borrow_mut().define_property(heap, key, descriptor),
            None => Ok(false),
        }
    }
    fn property_delete(&mut self, heap: &mut Heap, key: &PropertyKey) -> bool {
        if self.revoked {
            return false;
        }
        match self.target_object() {
            Some(target) => target.borrow_mut().property_delete(heap, key),
            None => false,
        }
    }
    fn has_own_property(&self, key: &PropertyKey) -> bool {
        if self.revoked {
            return false;
        }
        match self.target_object() {
            Some(target) => target.borrow().has_own_property(key),
            None => false,
        }
    }
    fn own_keys(&self) -> Vec<PropertyKey> {
        if self.revoked {
            return Vec::new();
        }
        match self.target_object() {
            Some(target) => target.borrow().own_keys(),
            None => Vec::new(),
        }
    }
    fn get_prototype(&self) -> Option<Gc<Object>> {
        if self.revoked {
            return self.base.get_prototype();
        }
        match self.target_object() {
            Some(target) => target.borrow().get_prototype(),
            None => self.base.get_prototype(),
        }
    }
    fn set_prototype(&mut self, proto: Option<Gc<Object>>) -> bool {
        if let Some(target) = self.target_object() {
            if !self.revoked {
                return target.borrow_mut().set_prototype(proto);
            }
        }
        self.base.set_prototype(proto)
    }
    fn is_extensible(&self) -> bool {
        match self.target_object() {
            Some(target) if !self.revoked => target.borrow().is_extensible(),
            _ => self.base.is_extensible(),
        }
    }
    fn prevent_extensions(&mut self) {
        if let Some(target) = self.target_object() {
            if !self.revoked {
                target.borrow_mut().prevent_extensions();
                return;
            }
        }
        self.base.prevent_extensions();
    }
    fn is_frozen(&self) -> bool {
        match self.target_object() {
            Some(target) if !self.revoked => target.borrow().is_frozen(),
            _ => self.base.is_frozen(),
        }
    }
    fn freeze(&mut self) {
        if let Some(target) = self.target_object() {
            if !self.revoked {
                target.borrow_mut().freeze();
                return;
            }
        }
        self.base.freeze();
    }
    fn is_sealed(&self) -> bool {
        match self.target_object() {
            Some(target) if !self.revoked => target.borrow().is_sealed(),
            _ => self.base.is_sealed(),
        }
    }
    fn seal(&mut self) {
        if let Some(target) = self.target_object() {
            if !self.revoked {
                target.borrow_mut().seal();
                return;
            }
        }
        self.base.seal();
    }
    fn class_name(&self) -> &'static str {
        // A proxy of an array prints as an array: `Object.prototype.toString.call`
        // answers the *target's* class (ES 10.5.20).
        match self.target_object() {
            Some(target) if !self.revoked => target.borrow().class_name(),
            _ => "Proxy",
        }
    }
}

/// 自有属性委托 [`OrdinaryObject`]（shape 槽位 / `attrs` / 字典模式）；
/// Map 特有的 `entries` 保持不变，ephemeron 支持仍读这份数据。
#[derive(Debug)]
pub struct MapObject {
    base: OrdinaryObject,
    entries: Vec<Option<(Value, Value)>>,
}

impl MapObject {
    pub fn new(prototype: Option<Gc<Object>>) -> Self {
        let mut base = OrdinaryObject::new();
        if let Some(proto) = prototype {
            base.set_prototype(Some(proto));
        }
        Self {
            entries: Vec::new(),
            base,
        }
    }

    /// Number of live entries (`Map.prototype.size`).
    pub fn size(&self) -> usize {
        self.entries.iter().filter(|e| e.is_some()).count()
    }

    /// Index of `key`, or `None` when the map does not hold it.
    pub fn index_of(&self, key: &Value) -> Option<usize> {
        let key = map_key(key.clone());
        self.entries.iter().position(|slot| {
            slot.as_ref()
                .is_some_and(|(k, _)| same_value_zero(k, &key))
        })
    }

    pub fn has(&self, key: &Value) -> bool {
        self.index_of(key).is_some()
    }

    pub fn get(&self, key: &Value) -> Option<Value> {
        let key = map_key(key.clone());
        self.entries.iter().find_map(|slot| match slot {
            Some((k, v)) if same_value_zero(k, &key) => Some(v.clone()),
            _ => None,
        })
    }

    /// `Map.prototype.set`: an existing key keeps its position, a new one is
    /// appended, and `-0` is stored as `+0`.
    pub fn set(&mut self, key: Value, value: Value) {
        let key = map_key(key);
        if let Some(idx) = self.index_of(&key) {
            if let Some(slot) = self.entries.get_mut(idx) {
                *slot = Some((key, value));
            }
            return;
        }
        self.entries.push(Some((key, value)));
    }

    /// `Map.prototype.delete`: replaces the entry with a tombstone so that live
    /// iterators keep their positions.
    pub fn delete(&mut self, key: &Value) -> bool {
        match self.index_of(key) {
            Some(idx) => {
                self.entries[idx] = None;
                true
            }
            None => false,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    // ── Ephemeron 支持（`WeakMap` 的弱语义，见 `docs/GC-DESIGN.md`） ──
    //
    // `WeakMap` 的条目是**弱引用**：键活着才保住值，键死了条目就该消失。
    // 收集器在主 mark 阶段**不** trace 这些条目（`Trace for WeakMapObject` 只
    // trace 自身属性与原型），否则键会被 map 自己保活，"weak" 就不成立。真正的
    // 处理放在 mark 之后、sweep 之前的 ephemeron 阶段，由下面三个方法配合完成。

    /// 只 trace 原型与自身属性 —— **不含条目**。
    pub(crate) fn trace_shallow(&self, out: &mut Worklist) {
        // base 覆盖原型、快速模式槽位 / `attrs` 与字典模式的表；`entries`
        // 不在这里追，交给收集器的 ephemeron 阶段。
        self.base.trace(out);
    }

    /// 把**键存活**的条目的值追加到 `out`，供收集器继续标记。
    pub(crate) fn values_of_alive_keys(
        &self,
        alive: &dyn Fn(&Value) -> bool,
        out: &mut Worklist,
    ) {
        for (k, v) in self.entries.iter().flatten() {
            if alive(k) {
                v.trace(out);
            }
        }
    }

    /// 删掉**键不存活**的条目（留墓碑，与 `delete` 一致），返回删掉的条数。
    pub(crate) fn retain_alive_keys(&mut self, alive: &dyn Fn(&Value) -> bool) -> usize {
        let mut removed = 0;
        for slot in self.entries.iter_mut() {
            if let Some((k, _)) = slot {
                if !alive(k) {
                    *slot = None;
                    removed += 1;
                }
            }
        }
        removed
    }

    /// The live entry at `idx`, skipping tombstones — the step a Map iterator
    /// makes. `None` means the iteration is finished.
    pub fn entry_from(&self, idx: usize) -> Option<(usize, Value, Value)> {
        self.entries
            .iter()
            .enumerate()
            .skip(idx)
            .find_map(|(i, slot)| match slot {
                Some((k, v)) => Some((i, k.clone(), v.clone())),
                None => None,
            })
    }
}

delegate_js_object!(MapObject, base, ObjectKind::Map, "Map");

// ─────────────────────────────────────────────────────────
// WeakMapObject / WeakSetObject — `WeakMap` / `WeakSet` (ES 23.3, 23.4)
// ─────────────────────────────────────────────────────────

/// `WeakMap` instance.
///
/// **弱语义已落地**（`Heap::mark_ephemerons`）：条目**不**保活键，键死了条目就在
/// 收集时被删掉；键活着则值被保住（含"值只被 WeakMap 指着"的情形 —— 由 ephemeron
/// 阶段迭代到不动点处理）。`Trace` 只 trace 自身属性与原型，条目是弱引用。
///
/// 规格其余部分照旧：对象键、`get`/`has`/`delete` 对非对象的回答、无 `size`、
/// 不可迭代、无 `clear`。
#[derive(Debug)]
pub struct WeakMapObject {
    inner: MapObject,
}

impl WeakMapObject {
    pub fn new(prototype: Option<Gc<Object>>) -> Self {
        Self {
            inner: MapObject::new(prototype),
        }
    }

    pub fn get(&self, key: &Value) -> Option<Value> {
        self.inner.get(key)
    }

    /// Returns the map so `set` can chain. The caller has already checked that
    /// `key` is an object (ES 23.3.3.5 step 3).
    pub fn set(&mut self, key: Value, value: Value) {
        self.inner.set(key, value);
    }

    pub fn has(&self, key: &Value) -> bool {
        self.inner.has(key)
    }

    pub fn delete(&mut self, key: &Value) -> bool {
        self.inner.delete(key)
    }

    /// Ephemeron 阶段用：先把键存活的条目的值交给收集器标记，再删掉键已死的条目。
    /// `alive` 由收集器给出（键的槽是否被 Marked）。返回删掉的条数。
    pub(crate) fn weak_ephemeron_step(
        &mut self,
        alive: &dyn Fn(&Value) -> bool,
        out: &mut Worklist,
    ) -> usize {
        self.inner.values_of_alive_keys(alive, out);
        self.inner.retain_alive_keys(alive)
    }
}

// WeakMap / WeakSet 的委托实现复用文件开头的 `delegate_js_object!`：
// `inner` 是 MapObject / SetObject，它们自己已经委托到 `OrdinaryObject`。
delegate_js_object!(WeakMapObject, inner, ObjectKind::WeakMap, "WeakMap");

/// `WeakSet` instance — 弱语义同 [`WeakMapObject`]（值即键，故只需"死了就删"）。
#[derive(Debug)]
pub struct WeakSetObject {
    inner: SetObject,
}

impl WeakSetObject {
    pub fn new(prototype: Option<Gc<Object>>) -> Self {
        Self {
            inner: SetObject::new(prototype),
        }
    }

    /// The caller has already checked that `value` is an object.
    pub fn add(&mut self, value: Value) {
        self.inner.add(value);
    }

    pub fn has(&self, value: &Value) -> bool {
        self.inner.has(value)
    }

    pub fn delete(&mut self, value: &Value) -> bool {
        self.inner.delete(value)
    }

    /// Ephemeron 阶段用：`WeakSet` 的值就是键，所以只需删掉已死的条目。
    /// 返回删掉的条数。
    pub(crate) fn weak_ephemeron_step(&mut self, alive: &dyn Fn(&Value) -> bool) -> usize {
        self.inner.retain_alive(alive)
    }
}

delegate_js_object!(WeakSetObject, inner, ObjectKind::WeakSet, "WeakSet");

// ─────────────────────────────────────────────────────────
// SetObject — `Set` instances (ES 23.2)
// ─────────────────────────────────────────────────────────

/// An ES6 `Set`: values in insertion order, looked up by `SameValueZero`.
///
/// Same storage discipline as [`MapObject`] — tombstones instead of splicing,
/// because Set iterators are live (`delete` during iteration must not make the
/// walk skip the entry that shifts into the freed slot).
/// 自有属性委托 [`OrdinaryObject`]，Set 特有的 `entries` 保持不变。
#[derive(Debug)]
pub struct SetObject {
    base: OrdinaryObject,
    entries: Vec<Option<Value>>,
}

impl SetObject {
    pub fn new(prototype: Option<Gc<Object>>) -> Self {
        let mut base = OrdinaryObject::new();
        if let Some(proto) = prototype {
            base.set_prototype(Some(proto));
        }
        Self {
            entries: Vec::new(),
            base,
        }
    }

    pub fn size(&self) -> usize {
        self.entries.iter().filter(|e| e.is_some()).count()
    }

    pub fn index_of(&self, value: &Value) -> Option<usize> {
        let value = map_key(value.clone());
        self.entries.iter().position(|slot| {
            slot.as_ref().is_some_and(|v| same_value_zero(v, &value))
        })
    }

    pub fn has(&self, value: &Value) -> bool {
        self.index_of(value).is_some()
    }

    /// `Set.prototype.add` — `-0` is stored as `+0`, a duplicate is a no-op.
    pub fn add(&mut self, value: Value) {
        let value = map_key(value);
        if self.index_of(&value).is_some() {
            return;
        }
        self.entries.push(Some(value));
    }

    pub fn delete(&mut self, value: &Value) -> bool {
        match self.index_of(value) {
            Some(idx) => {
                self.entries[idx] = None;
                true
            }
            None => false,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    // ── Ephemeron 支持（`WeakSet` 的弱语义） ──
    //
    // `WeakSet` 条目的值**就是**键，所以只需"值活着就留着，死了就删"，没有需要
    // 额外标记的值（`MapObject` 那边还要标记值，见那里的同名注释）。

    /// 只 trace 原型与自身属性 —— **不含条目**。
    pub(crate) fn trace_shallow(&self, out: &mut Worklist) {
        // base 覆盖原型、快速模式槽位 / `attrs` 与字典模式的表；`entries`
        // 不在这里追，交给收集器的 ephemeron 阶段。
        self.base.trace(out);
    }

    /// 删掉**不存活**的条目（留墓碑，与 `delete` 一致），返回删掉的条数。
    pub(crate) fn retain_alive(&mut self, alive: &dyn Fn(&Value) -> bool) -> usize {
        let mut removed = 0;
        for slot in self.entries.iter_mut() {
            if let Some(v) = slot {
                if !alive(v) {
                    *slot = None;
                    removed += 1;
                }
            }
        }
        removed
    }

    /// The live value at or after `idx`, skipping tombstones (ES 23.2.5.2.1).
    pub fn entry_from(&self, idx: usize) -> Option<(usize, Value)> {
        self.entries
            .iter()
            .enumerate()
            .skip(idx)
            .find_map(|(i, slot)| slot.as_ref().map(|v| (i, v.clone())))
    }
}

delegate_js_object!(SetObject, base, ObjectKind::Set, "Set");

// ─────────────────────────────────────────────────────────
// GeneratorObject — `function*` instances (ES 25.4)
// ─────────────────────────────────────────────────────────

/// ES 25.4.2 generator states.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GeneratorState {
    /// `function*` called, body not started.
    SuspendedStart,
    /// Paused at a `yield`.
    SuspendedYield,
    /// Running (re-entry is a TypeError in the spec; here it cannot happen
    /// because resume is not re-entrant).
    Executing,
    /// The body returned or threw.
    Completed,
}

/// A generator frame that has been lifted out of the VM's value stack.
///
/// The VM keeps locals, arguments and expression temporaries in one contiguous
/// slice of `data_stack`, so a generator can be suspended by copying that slice
/// out and resumed by copying it back — no separate frame representation, and no
/// change to how the body is compiled.
#[derive(Debug, Clone)]
pub struct SuspendedFrame {
    /// The frame's slice of the value stack, arguments first.
    pub data: Vec<Value>,
    /// Number of leading slots that are arguments: `[rbp-argc, rbp)`.
    pub argc: usize,
    /// `rsp - rbp` at suspension time.
    pub bp_offset: usize,
    /// Index of the `Yield` instruction that suspended the frame; resuming
    /// writes the sent value and continues at `pc + 1`.
    pub pc: usize,
    pub this: Value,
    pub function_val: Value,
    pub closure_maps: Vec<std::collections::HashMap<u32, crate::vm::EnvCell>>,
    /// The 19-slot register file. It is **global**, not per frame, so a value
    /// held in a register across a `yield` has to travel with the frame.
    pub registers: [Value; 19],
    /// Iterators this frame's `yield*` left open. An abrupt completion has to
    /// close them (ES 14.4.14 step 5.c).
    pub delegates: Vec<Value>,
    /// Exception handlers that were live at the `yield`. Without them a
    /// `try`/`finally` around the suspension point would be forgotten — the
    /// `finally` would never run.
    pub seh: Vec<crate::vm::SehRecord>,
    // NOTE: no SEH records here — a `try` around a `yield` is out of scope for
    // the first generator increment (M4 follow-up), so a generator body with an
    // exception handler is simply not resumable across it.
}

/// A generator object.
///
/// `next()` is a native (`__gen_next__<id>`) rather than an own property, so it
/// can reach the VM and drive the body; `[Symbol.iterator]` returns the object
/// itself, which is what makes it usable in `for-of` and spread.
#[derive(Debug)]
pub struct GeneratorObject {
    pub id: u64,
    pub func_id: u32,
    pub state: GeneratorState,
    /// Arguments captured at call time (used for the very first resume).
    pub args: Vec<Value>,
    pub this: Value,
    pub captured_new_target: Option<Value>,
    /// Captured cells, exactly like [`FunctionObject::captured_vars`]: the
    /// generator's body sees the *same* bindings its defining scope does.
    pub captured_vars: Vec<(u32, crate::vm::EnvCell)>,
    /// `Some` 只在挂起于 `yield` 期间。
    ///
    /// **装箱是为了压住 `Object` 枚举的尺寸**：枚举尺寸 = 最大变体，而
    /// `SuspendedFrame` 内联了 `[Value; 19]`（304 B）—— 不装箱它就是最大变体
    /// （624 B），于是**每个**对象（哪怕只是个 `{}`）都要为生成器付账。
    /// 见 `docs/GC-DESIGN.md` §4.1。
    pub suspended: Option<Box<SuspendedFrame>>,
    /// 预先构造的原生方法 Value（`[Symbol.iterator]` / `next` / `return` / `throw`）。
    ///
    /// `property_get` 是 `&self`、拿不到堆；这些句柄在构造点（有堆）一次性生成。
    header: ObjectHeader,
    iterator_fn: Value,
    next_fn: Value,
    return_fn: Value,
    throw_fn: Value,
}

impl GeneratorObject {
    pub fn new(heap: &mut Heap, id: u64, func_id: u32, args: Vec<Value>, this: Value) -> Self {
        let mk = |heap: &mut Heap, name: String, state: crate::vm::native::NativeState| {
            Value::Object(heap.alloc(Object::NativeFunction(
                NativeFunctionObject::new(&name, crate::vm::native::NativeEntry::State(state)),
            )))
        };
        let iterator_fn = mk(
            heap,
            format!("{}{}", crate::vm::iterator::GENERATOR_ITERATOR_PREFIX, id),
            crate::vm::native::NativeState::GeneratorIterator(id),
        );
        let next_fn = mk(
            heap,
            format!("{}{}", crate::vm::iterator::GENERATOR_NEXT_PREFIX, id),
            crate::vm::native::NativeState::GeneratorNext(id),
        );
        let return_fn = mk(
            heap,
            format!("{}{}", crate::vm::iterator::GENERATOR_RETURN_PREFIX, id),
            crate::vm::native::NativeState::GeneratorReturn(id),
        );
        let throw_fn = mk(
            heap,
            format!("{}{}", crate::vm::iterator::GENERATOR_THROW_PREFIX, id),
            crate::vm::native::NativeState::GeneratorThrow(id),
        );
        Self {
            id,
            func_id,
            state: GeneratorState::SuspendedStart,
            args,
            this,
            captured_new_target: None,
            captured_vars: Vec::new(),
            suspended: None,
            header: ObjectHeader::new(),
            iterator_fn,
            next_fn,
            return_fn,
            throw_fn,
        }
    }
}

impl JSObject for GeneratorObject {
    fn kind(&self) -> ObjectKind {
        ObjectKind::Generator
    }


    fn property_get(&self, key: &PropertyKey) -> Option<PropertyDescriptor> {
        // Generators are iterable: `gen[Symbol.iterator]()` is `gen` itself.
        if *key == crate::vm::iterator::iterator_symbol_key() {
            return Some(PropertyDescriptor::data_descriptor(self.iterator_fn.clone()));
        }
        if key.is("next") {
            Some(PropertyDescriptor::data_descriptor(self.next_fn.clone()))
        } else if key.is("return") {
            Some(PropertyDescriptor::data_descriptor(self.return_fn.clone()))
        } else if key.is("throw") {
            Some(PropertyDescriptor::data_descriptor(self.throw_fn.clone()))
        } else {
            None
        }
    }

    fn property_set(
        &mut self,
        _heap: &mut Heap,
        _key: PropertyKey,
        _value: Value,
    ) -> Result<bool, PropertyError> {
        Ok(true)
    }

    fn define_property(
        &mut self,
        _heap: &mut Heap,
        _key: PropertyKey,
        _desc: PropertyDescriptor,
    ) -> Result<bool, PropertyError> {
        Ok(true)
    }

    fn property_delete(&mut self, _heap: &mut Heap, _key: &PropertyKey) -> bool {
        true
    }

    fn has_own_property(&self, key: &PropertyKey) -> bool {
        *key == crate::vm::iterator::iterator_symbol_key()
            || key.is("next") || key.is("return") || key.is("throw")
    }

    fn own_keys(&self) -> Vec<PropertyKey> {
        vec![
            PropertyKey::well_known("next").expect("well-known name"),
            PropertyKey::well_known("return").expect("well-known name"),
            PropertyKey::well_known("throw").expect("well-known name"),
        ]
    }

    fn get_prototype(&self) -> Option<Gc<Object>> {
        self.header.prototype()
    }

    fn set_prototype(&mut self, proto: Option<Gc<Object>>) -> bool {
        self.header.set_prototype(proto)
    }

    fn is_extensible(&self) -> bool {
        true
    }

    fn prevent_extensions(&mut self) {}

    fn is_frozen(&self) -> bool {
        false
    }

    fn freeze(&mut self) {}

    fn is_sealed(&self) -> bool {
        false
    }

    fn seal(&mut self) {}

    fn class_name(&self) -> &'static str {
        "Generator"
    }

    fn to_primitive(&self, _hint: &str) -> Result<Value, String> {
        Ok(Value::string("[object Generator]"))
    }
}

// ─────────────────────────────────────────────────────────
// GC：对象的**子引用**（`docs/GC-DESIGN.md` §8.1）
//
// ⚠️ 每个含 `Gc` / `Value` 字段的类型都必须在这里出现。**漏一个字段不会报错**，
//    只会在某次收集之后读到一个已被回收的槽 —— 静默 UAF（INV-3）。
//    新增这类字段时，必须同步补进来。
//
// **trace 绝不 panic**：内部 `RefCell` 一律用 `try_borrow()`，撞上正在进行的可变
//    借用就跳过 —— 少标记一个对象只会让它多活一轮，绝不会造成 UAF（INV-5）。
// ─────────────────────────────────────────────────────────

use crate::vm::gc::{Trace, Worklist};

impl Trace for PropertyTable {
    fn trace(&self, out: &mut Worklist) {
        for desc in self.values.values() {
            desc.trace(out);
        }
    }
}

impl Trace for PropertyDescriptor {
    fn trace(&self, out: &mut Worklist) {
        self.value.trace(out);
        self.getter.trace(out);
        self.setter.trace(out);
    }
}

impl Trace for OrdinaryObject {
    fn trace(&self, out: &mut Worklist) {
        self.header.prototype().trace(out);
        // 快速模式的槽位值 / 非默认描述符，以及字典模式那张表（二选一，都追一遍
        // 也没错：`to_dict` 之后另外两个字段已经清空）。
        for value in &self.slots {
            value.trace(out);
        }
        self.attrs.trace(out);
        if let Some(dict) = &self.dict {
            dict.trace(out);
        }
    }
}

impl Trace for IndexedElements {
    fn trace(&self, out: &mut Worklist) {
        for value in &self.slots {
            value.trace(out);
        }
        // 非默认描述符与 accessor 现在也归索引存储所有，必须一并入根。
        for desc in self.entries.values() {
            desc.trace(out);
        }
    }
}

impl Trace for ArrayObject {
    fn trace(&self, out: &mut Worklist) {
        self.header.prototype().trace(out);
        self.properties.trace(out);
        self.elements.trace(out);
    }
}

impl Trace for FunctionObject {
    fn trace(&self, out: &mut Worklist) {
        // `base` 覆盖原型、快速模式槽位/attrs 与字典模式的表（三路都由
        // `Trace for OrdinaryObject` 负责），别在这里再拆一遍，漏一路就是静默 UAF。
        self.base.trace(out);
        self.captured_this.trace(out);
        self.captured_new_target.trace(out);
        // `Vec<(String, EnvCell)>`：容器 impl 覆盖不到元组，手工拆；
        // `Trace for EnvCell` 会追进 cell 里的值（见 `vm::gc`）。
        for (_, cell) in &self.captured_vars {
            cell.trace(out);
        }
    }
}

impl Trace for NativeFunctionObject {
    fn trace(&self, out: &mut Worklist) {
        // base 覆盖原型、快速模式槽位 / `attrs` 与字典模式那张表。
        self.base.trace(out);
    }
}

impl Trace for PrimitiveWrapperObject {
    fn trace(&self, out: &mut Worklist) {
        // base 覆盖原型、快速模式槽位 / `attrs` 与字典模式那张表。
        self.base.trace(out);
        self.primitive.trace(out);
    }
}

impl Trace for DateObject {
    fn trace(&self, out: &mut Worklist) {
        self.base.trace(out);
    }
}

impl Trace for RegExpObject {
    fn trace(&self, out: &mut Worklist) {
        self.base.trace(out);
    }
}

impl Trace for PromiseObject {
    fn trace(&self, out: &mut Worklist) {
        self.base.trace(out);
        self.value.trace(out);
        self.reactions.trace(out);
    }
}

impl Trace for GlobalObject {
    fn trace(&self, out: &mut Worklist) {
        // `Object.prototype`：全局对象的 `[[Prototype]]` 是它的一条根（和其它变体
        // 一样走 header）。
        self.header.prototype().trace(out);
        // 全局对象的属性就是那个共享的 `store`（它不是 PropertyTable）。
        if let Ok(store) = self.store.try_borrow() {
            for v in store.values() {
                v.trace(out);
            }
        }
    }
}

impl Trace for ArrayBufferObject {
    fn trace(&self, out: &mut Worklist) {
        self.base.trace(out);
    }
}

impl Trace for TypedArrayObject {
    fn trace(&self, out: &mut Worklist) {
        self.base.trace(out);
        self.buffer.trace(out);
    }
}

impl Trace for DataViewObject {
    fn trace(&self, out: &mut Worklist) {
        self.base.trace(out);
        self.buffer.trace(out);
    }
}

impl Trace for ProxyObject {
    fn trace(&self, out: &mut Worklist) {
        self.base.trace(out);
        self.target.trace(out);
        self.handler.trace(out);
    }
}

impl Trace for MapObject {
    fn trace(&self, out: &mut Worklist) {
        // base 覆盖原型、快速模式槽位 / `attrs` 与字典模式那张表。
        self.base.trace(out);
        // `Vec<Option<(Value, Value)>>`
        for entry in &self.entries {
            if let Some((k, v)) = entry {
                k.trace(out);
                v.trace(out);
            }
        }
    }
}

impl Trace for SetObject {
    fn trace(&self, out: &mut Worklist) {
        // base 覆盖原型、快速模式槽位 / `attrs` 与字典模式那张表。
        self.base.trace(out);
        for entry in &self.entries {
            entry.trace(out);
        }
    }
}

/// WeakMap / WeakSet 的条目本轮**按强引用** trace。
///
/// 不 trace 会让一个仍可达的 WeakMap 读到已被回收的槽（UAF）；强 trace 的代价是
/// "条目不回收" —— 与当前行为一致，无回归。真正的弱语义要 ephemeron marking，另做。
/// `WeakMap` / `WeakSet` 的条目是**弱引用**，所以这里只 trace 自身属性与原型 ——
/// **条目不 trace**，否则键会被容器自己保活，"weak" 就不成立。
///
/// 真正的处理在收集器的 ephemeron 阶段（mark 之后、sweep 之前）：键已标记 ⇒
/// 把值标记（值可能牵出新的可达对象，故要迭代到不动点）；键未标记 ⇒ 条目删掉。
/// 见 `Heap::mark_ephemerons`。
impl Trace for WeakMapObject {
    fn trace(&self, out: &mut Worklist) {
        self.inner.trace_shallow(out);
    }
}

impl Trace for WeakSetObject {
    fn trace(&self, out: &mut Worklist) {
        self.inner.trace_shallow(out);
    }
}

impl Trace for SuspendedFrame {
    fn trace(&self, out: &mut Worklist) {
        self.data.trace(out);
        self.this.trace(out);
        self.function_val.trace(out);
        // `Vec<HashMap<String, EnvCell>>`：容器 impl 覆盖不到 cell，手工拆。
        for map in &self.closure_maps {
            for cell in map.values() {
                cell.trace(out);
            }
        }
        self.registers.trace(out);
        self.delegates.trace(out);
        // `Vec<SehRecord>`：`Trace for SehRecord` 在 `vm::trace`。
        self.seh.trace(out);
    }
}

impl Trace for GeneratorObject {
    fn trace(&self, out: &mut Worklist) {
        self.header.prototype().trace(out);
        self.args.trace(out);
        self.this.trace(out);
        self.captured_new_target.trace(out);
        for (_, cell) in &self.captured_vars {
            cell.trace(out);
        }
        // `Option<Box<SuspendedFrame>>`：只在挂起期间有值。
        self.suspended.trace(out);
        self.iterator_fn.trace(out);
        self.next_fn.trace(out);
        self.return_fn.trace(out);
        self.throw_fn.trace(out);
    }
}
#[cfg(test)]
mod shape_tests {
    use super::*;
    use crate::vm::property::{PropertyDescriptor, PropertyKey};

    fn plain(value: Value) -> PropertyDescriptor {
        PropertyDescriptor::data_descriptor(value)
    }

    /// 同布局的两个对象共享同一个 `Shape`（这是"形状"能省掉属性表哈希的前提）。
    #[test]
    fn objects_with_the_same_layout_share_a_shape() {
        let mut heap = Heap::new();
        let mut a = OrdinaryObject::new();
        let mut b = OrdinaryObject::new();
        let key = PropertyKey::intern(&mut heap, "x");

        a.property_set(&mut heap, key, Value::Number(1.0)).unwrap();
        b.property_set(&mut heap, key, Value::Number(2.0)).unwrap();

        let shape_a = a.shape.clone().expect("加过属性就有形状");
        let shape_b = b.shape.clone().expect("加过属性就有形状");
        assert!(std::rc::Rc::ptr_eq(&shape_a, &shape_b));

        assert_eq!(a.property_get(&key).unwrap().value, Value::Number(1.0));
        assert_eq!(b.property_get(&key).unwrap().value, Value::Number(2.0));
    }

    /// 非默认属性（不可枚举）仍然读得回来，且赋值要落在它自己那份描述符上
    /// —— 只写槽位会让 `e.message = undefined` 看起来没生效。
    #[test]
    fn non_default_attributes_are_kept_and_written_back() {
        let mut heap = Heap::new();
        let mut obj = OrdinaryObject::new();
        let key = PropertyKey::intern(&mut heap, "message");
        let mut desc = plain(Value::string("x"));
        desc.enumerable = false;
        obj.define_property(&mut heap, key, desc).unwrap();

        let got = obj.property_get(&key).expect("有这个属性");
        assert!(!got.enumerable, "不可枚举要保住");

        obj.property_set(&mut heap, key, Value::Undefined).unwrap();
        assert_eq!(
            obj.property_get(&key).expect("还在").value,
            Value::Undefined
        );
    }

    /// 删过属性就转字典模式：剩下的属性一个不少，顺序仍按 `OrdinaryOwnPropertyKeys`。
    #[test]
    fn deleting_switches_to_dictionary_mode() {
        let mut heap = Heap::new();
        let mut obj = OrdinaryObject::new();
        let a = PropertyKey::intern(&mut heap, "a");
        let b = PropertyKey::intern(&mut heap, "b");
        obj.property_set(&mut heap, a, Value::Number(1.0)).unwrap();
        obj.property_set(&mut heap, b, Value::Number(2.0)).unwrap();

        assert!(obj.dict.is_none());
        assert!(obj.property_delete(&mut heap, &a));
        assert!(obj.dict.is_some(), "删除之后应转为字典模式");
        assert!(!obj.has_own_property(&a));
        assert!(obj.has_own_property(&b));
        assert_eq!(obj.property_get(&b).unwrap().value, Value::Number(2.0));
        assert_eq!(obj.own_keys(), vec![b]);
    }

    /// 索引键按升序排在字符串键之前（形状记的是创建顺序，这一遍排序不能省）。
    #[test]
    fn own_keys_put_array_indices_first() {
        let mut heap = Heap::new();
        let mut obj = OrdinaryObject::new();
        let length = PropertyKey::intern(&mut heap, "length");
        obj.property_set(&mut heap, length, Value::Number(2.0)).unwrap();
        obj.property_set(&mut heap, PropertyKey::from_index(0), Value::string("p"))
            .unwrap();
        obj.property_set(&mut heap, PropertyKey::from_index(1), Value::string("q"))
            .unwrap();

        assert_eq!(
            obj.own_keys(),
            vec![
                PropertyKey::from_index(0),
                PropertyKey::from_index(1),
                length
            ]
        );
    }

    /// 冻结 / 密封把属性标成不可配置（数据属性还额外标成只读）。
    #[test]
    fn freeze_and_seal_mark_the_own_properties() {
        let mut heap = Heap::new();
        let mut obj = OrdinaryObject::new();
        let key = PropertyKey::intern(&mut heap, "x");
        obj.property_set(&mut heap, key, Value::Number(1.0)).unwrap();

        obj.freeze();
        let desc = obj.property_get(&key).expect("还在");
        assert!(!desc.writable);
        assert!(!desc.configurable);
        assert!(obj.is_frozen());
    }

    /// 函数对象的 `length` / `name` 是**非默认**描述符：换到形状槽位之后仍要
    /// 读得回三个属性位；同布局的函数还必须共享同一个形状。
    #[test]
    fn function_metadata_lives_in_shape_slots() {
        let mut heap = Heap::new();
        let mut a = FunctionObject::new(1, "a");
        let mut b = FunctionObject::new(2, "b");
        let length = PropertyKey::well_known("length").expect("well-known name");
        let name = PropertyKey::well_known("name").expect("well-known name");
        let mut meta = plain(Value::Number(2.0));
        meta.writable = false;
        meta.enumerable = false;
        for f in [&mut a, &mut b] {
            f.define_property(&mut heap, length, meta.clone()).unwrap();
            f.define_property(&mut heap, name, plain(Value::string("f")))
                .unwrap();
        }

        let desc = a.property_get(&length).expect("length 还在");
        assert_eq!(desc.value, Value::Number(2.0));
        assert!(!desc.writable);
        assert!(!desc.enumerable);
        assert!(desc.configurable);
        assert_eq!(a.own_keys(), vec![length, name]);
        assert!(
            std::rc::Rc::ptr_eq(
                a.base.shape.as_ref().expect("加过属性就有形状"),
                b.base.shape.as_ref().expect("加过属性就有形状"),
            ),
            "同布局的函数对象必须共享形状"
        );
        // 只读的 `length` 不能被普通赋值覆盖（旧的属性表实现会把描述符冲掉）。
        assert!(a.property_set(&mut heap, length, Value::Number(9.0)).is_err());
        assert_eq!(
            a.property_get(&length).expect("还在").value,
            Value::Number(2.0)
        );
    }

    /// 删函数属性会降级成字典模式，剩下的描述符属性一个不少。
    #[test]
    fn function_property_delete_switches_to_dictionary_mode() {
        let mut heap = Heap::new();
        let mut f = FunctionObject::new(1, "f");
        let length = PropertyKey::well_known("length").expect("well-known name");
        let name = PropertyKey::well_known("name").expect("well-known name");
        let mut meta = plain(Value::Number(1.0));
        meta.enumerable = false;
        f.define_property(&mut heap, length, meta).unwrap();
        f.define_property(&mut heap, name, plain(Value::string("f")))
            .unwrap();

        assert!(f.base.dict.is_none());
        assert!(f.property_delete(&mut heap, &name));
        assert!(f.base.dict.is_some(), "删除之后应转为字典模式");
        assert!(!f.has_own_property(&name));
        assert!(
            !f.property_get(&length).expect("length 还在").enumerable,
            "字典模式要保住非默认描述符"
        );
        assert_eq!(f.own_keys(), vec![length]);
    }

    /// 冻结函数时，属性位和头部要一起变（委托之前 `seal` 只调了
    /// `prevent_extensions`，冻结/密封的状态是错的）。
    #[test]
    fn freezing_a_function_marks_its_own_properties() {
        let mut heap = Heap::new();
        let mut f = FunctionObject::new(1, "f");
        let length = PropertyKey::well_known("length").expect("well-known name");
        f.define_property(&mut heap, length, plain(Value::Number(1.0)))
            .unwrap();

        f.freeze();
        assert!(f.is_frozen());
        let desc = f.property_get(&length).expect("还在");
        assert!(!desc.writable);
        assert!(!desc.configurable);
        assert!(!f.property_delete(&mut heap, &length));
    }

    /// String 包装的虚拟属性不占槽位，普通自有属性仍走形状；键序不变。
    #[test]
    fn string_wrapper_keeps_virtual_keys_and_shape_backed_own_keys() {
        let mut heap = Heap::new();
        let mut w = PrimitiveWrapperObject::new(Value::string("ab"), None);
        let length = PropertyKey::well_known("length").expect("well-known name");
        let x = PropertyKey::intern(&mut heap, "x");

        assert_eq!(
            w.property_get(&length).expect("length").value,
            Value::Number(2.0)
        );
        assert!(w.property_get(&PropertyKey::from_index(0)).is_some());
        assert!(w.property_get(&PropertyKey::from_index(2)).is_none());
        w.property_set(&mut heap, x, Value::Number(1.0)).unwrap();
        assert!(w.base.shape.is_some(), "自有属性应占形状槽位");
        assert_eq!(
            w.own_keys(),
            vec![
                PropertyKey::from_index(0),
                PropertyKey::from_index(1),
                length,
                x
            ]
        );
        assert!(w.property_set(&mut heap, length, Value::Number(9.0)).is_err());
        assert!(!w.property_delete(&mut heap, &length));
    }

    /// 非默认描述符、冻结与删除按 OrdinaryObject 的规则（旧实现会冲掉描述符）。
    #[test]
    fn number_wrapper_uses_shared_descriptor_rules() {
        let mut heap = Heap::new();
        let mut w = PrimitiveWrapperObject::new(Value::Number(1.0), None);
        let key = PropertyKey::intern(&mut heap, "x");
        let mut desc = plain(Value::Number(1.0));
        desc.writable = false;
        desc.enumerable = false;
        w.define_property(&mut heap, key, desc).unwrap();

        assert!(w.property_set(&mut heap, key, Value::Number(2.0)).is_err());
        assert!(!w.property_get(&key).expect("还在").writable);
        w.freeze();
        assert!(w.is_frozen());
        assert!(!w.property_delete(&mut heap, &key));
    }

    /// Map / Set 的自有属性也进 shape 槽位：非默认描述符、冻结与删除降级
    /// 都由共享存储给出，而 `entries` 完全不受影响。
    #[test]
    fn map_and_set_own_properties_live_in_shape_slots() {
        let mut heap = Heap::new();
        let mut m = MapObject::new(None);
        let mut s = SetObject::new(None);
        let key = PropertyKey::intern(&mut heap, "x");
        let mut desc = plain(Value::Number(1.0));
        desc.writable = false;
        desc.enumerable = false;
        m.define_property(&mut heap, key, desc.clone()).unwrap();
        s.define_property(&mut heap, key, desc).unwrap();

        assert!(m.base.shape.is_some(), "Map 自有属性应占形状槽位");
        assert!(s.base.shape.is_some(), "Set 自有属性应占形状槽位");
        assert!(!m.property_get(&key).expect("还在").writable);
        assert!(!s.property_get(&key).expect("还在").enumerable);

        m.freeze();
        s.freeze();
        assert!(m.is_frozen());
        assert!(s.is_frozen());
        assert!(!m.property_delete(&mut heap, &key));
        assert!(!s.property_delete(&mut heap, &key));

        // 集合条目是另一份存储，委托属性不影响它。
        m.set(Value::Number(1.0), Value::Number(2.0));
        s.add(Value::Number(3.0));
        assert_eq!(m.size(), 1);
        assert_eq!(s.size(), 1);
        assert!(s.has(&Value::Number(3.0)));
    }
}
