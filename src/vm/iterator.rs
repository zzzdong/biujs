//! Iterator protocol support (ES6 §25.1).
//!
//! Dual-path design:
//!
//! * **Native fast path** — arrays, strings and `arguments` objects iterate
//!   through a [`NativeIteratorObject`] that holds internal state directly.
//!   Stepping it allocates nothing and never calls user code.
//! * **Protocol slow path** — any other object goes through
//!   `src[Symbol.iterator]()`, and every step calls `iterator.next()`.
//!
//! The iterator state is wrapped in a real `JSObject` so it flows through
//! registers/stack like any other value; it is never exposed to user code
//! (only `MakeIterator`/`IterateNext`/`IteratorClose` consume it).

use std::cell::RefCell;
use std::rc::Rc;

use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::{JSObject, OrdinaryObject, delegate_js_object};
use crate::vm::property::{ObjectKind, PropertyDescriptor, PropertyError, PropertyKey};
use crate::vm::value::{SymbolData, Value};

/// Reserved id for the well-known `Symbol.iterator`.
///
/// The runtime counter (`SYMBOL_COUNTER`) starts at 1, so a value near
/// `u64::MAX` cannot collide with user-created symbols.
pub const ITERATOR_SYMBOL_ID: u64 = 0xFFFF_FFFF_FFFF_0000;

/// Internal name under which the `Symbol.iterator` native factory is
/// registered; dispatched by `call_native_by_name`.
pub const ITERATOR_NATIVE_NAME: &str = "__iterator_factory__";

/// `PropertyKey` for the well-known `Symbol.iterator`.
pub fn iterator_symbol_key() -> PropertyKey {
    PropertyKey::Symbol(ITERATOR_SYMBOL_ID)
}

/// The well-known `Symbol.iterator` value.
pub fn iterator_symbol_value() -> Value {
    Value::Symbol(Rc::new(SymbolData::new(
        Some("Symbol.iterator".to_string()),
        ITERATOR_SYMBOL_ID,
    )))
}

/// Which half of a Map entry a Map iterator yields (ES 23.1.5.4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MapIterKind {
    Key,
    Value,
    /// `[key, value]` pairs — what `Map.prototype.entries` and
    /// `Map.prototype[Symbol.iterator]` produce.
    Entry,
}

impl MapIterKind {
    /// Render one live entry as the value this iterator kind yields.
    fn project(&self, heap: &mut crate::vm::gc::Heap, key: Value, value: Value) -> Value {
        match self {
            MapIterKind::Key => key,
            MapIterKind::Value => value,
            MapIterKind::Entry => Value::Object(heap.alloc(Object::Array(
                crate::vm::object::ArrayObject::from_vec(vec![key, value]),
            ))),
        }
    }
}

impl NativeIteratorState {
    /// Which intrinsic iterator prototype this state belongs to. The internal
    /// `Js` wrapper is not exposed to user code and has no prototype method.
    pub fn prototype_kind(&self) -> Option<IteratorPrototypeKind> {
        match self {
            NativeIteratorState::Array { .. } | NativeIteratorState::ArrayLike { .. } => {
                Some(IteratorPrototypeKind::Array)
            }
            NativeIteratorState::String { .. } => Some(IteratorPrototypeKind::String),
            NativeIteratorState::Map { .. } => Some(IteratorPrototypeKind::Map),
            NativeIteratorState::Set { .. } => Some(IteratorPrototypeKind::Set),
            NativeIteratorState::Js { .. } => None,
        }
    }
}

/// Which shape a Set iterator yields (ES 23.2.5.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SetIterKind {
    /// `Set.prototype.keys` / `values` / `[Symbol.iterator]` — the value.
    Value,
    /// `Set.prototype.entries` — a `[value, value]` pair.
    Entry,
}

impl SetIterKind {
    fn project(&self, heap: &mut crate::vm::gc::Heap, value: Value) -> Value {
        match self {
            SetIterKind::Value => value,
            SetIterKind::Entry => Value::Object(heap.alloc(Object::Array(
                crate::vm::object::ArrayObject::from_vec(vec![value.clone(), value]),
            ))),
        }
    }
}

/// `Array.prototype.{keys,values,entries}` 三种口味（ES 23.1.3.28-30）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrayIterKind {
    Keys,
    Values,
    Entries,
}

/// Which intrinsic iterator prototype owns a `next` method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IteratorPrototypeKind {
    Array,
    String,
    Map,
    Set,
}

/// Internal state of an iterator produced by `MakeIterator`.
#[derive(Debug)]
pub enum NativeIteratorState {
    /// Fast path: snapshot of the elements at `MakeIterator` time.
    Array { items: Vec<Value>, idx: usize },
    /// **惰性**数组迭代器（ES 23.1.5.2.1 `%ArrayIteratorPrototype%.next`）：
    /// 每次前进都重新 `ToLength(Get(O, "length"))` 再 `Get(O, k)`。
    ///
    /// 快照版（`Array`）在"边迭代边改数组"时是错的：
    /// `Array.from(array, function (v) { array.splice(-1, 1); return 127; })`
    /// 该只走一半（`from/elements-deleted-after`），而快照会读完整个原始长度。
    /// 由 VM 的 `iterator_next` 处理（要跑 `[[Get]]`，`native_next` 没有 VM）。
    ArrayLike {
        source: Value,
        idx: usize,
        kind: ArrayIterKind,
    },
    /// Fast path: pre-split code units of the string.
    String { chars: Vec<Value>, idx: usize },
    /// Slow path: a JS iterator object from `src[Symbol.iterator]()`.
    Js { iterator: Value },
    /// A *live* iterator over a `Map`: it walks the map itself, so entries
    /// added during the iteration are visited and deleted ones are skipped.
    ///
    /// The map is held as `dyn JSObject` because an `Rc<RefCell<dyn …>>` cannot
    /// be downcast to a concrete `Rc`; each step downcasts through `as_any`.
    Map {
        map: Gc<Object>,
        kind: MapIterKind,
        idx: usize,
        /// Once the walk has run off the end, the iterator stays done even if
        /// new entries appear (ES 23.1.5.2.1 step 12: `[[MapIteratorMap]]` is
        /// cleared, so a later `next()` answers `undefined` immediately).
        done: bool,
    },
    /// A *live* iterator over a `Set` — same discipline as the `Map` one.
    Set {
        set: Gc<Object>,
        kind: SetIterKind,
        idx: usize,
        /// See the `Map` arm: exhaustion is permanent (`values-iteration-mutable`).
        done: bool,
    },
}

/// A `JSObject` wrapper around [`NativeIteratorState`].
#[derive(Debug)]
pub struct NativeIteratorObject {
    state: RefCell<NativeIteratorState>,
    /// Ordinary own-property storage and [[Prototype]] of the iterator
    /// instance. The public methods live on the intrinsic prototype objects,
    /// not on every iterator.
    properties: Box<OrdinaryObject>,
}

impl NativeIteratorObject {
    pub fn new(state: NativeIteratorState, prototype: Option<Gc<Object>>) -> Self {
        let mut properties = OrdinaryObject::with_class_name("Iterator");
        properties.set_prototype(prototype);
        Self {
            state: RefCell::new(state),
            properties: Box::new(properties),
        }
    }

    pub fn state(&self) -> &RefCell<NativeIteratorState> {
        &self.state
    }
}

delegate_js_object!(NativeIteratorObject, properties, ObjectKind::Ordinary, "Iterator");

/// Every remaining value of a native iterator, drained in one go.
///
/// `Array.from` needs this twice over: when the source *is* an iterator
/// (`str.matchAll(re)`, `arr.keys()`) and when it merely has to be turned into
/// one (a Set or a Map). `None` when `iter_val` is not a native iterator — a
/// generator, whose steps can run user code and so need the VM's `iterator_next`.
pub fn drain_native_iterator(heap: &mut crate::vm::gc::Heap, iter_val: &Value) -> Option<Vec<Value>> {
    let Value::Object(obj_ref) = iter_val else {
        return None;
    };
    let is_native = obj_ref
        .borrow().as_native_iterator()
        .is_some();
    if !is_native {
        return None;
    }
    let mut out = Vec::new();
    loop {
        // One step per borrow: `native_next` mutates the state, and a `RefMut`
        // held across the call would panic on the next turn of the loop.
        let next = {
            let borrowed = obj_ref.borrow();
            let iterator = borrowed.as_native_iterator()
                .expect("checked above");
            native_next(heap, &mut iterator.state().borrow_mut())
        };
        match next {
            Some(value) => out.push(value),
            None => break,
        }
    }
    Some(out)
}

/// Fast-path step for array/string iterators. `None` means exhausted.
pub fn native_next(
    heap: &mut crate::vm::gc::Heap,
    state: &mut NativeIteratorState,
) -> Option<Value> {
    match state {
        NativeIteratorState::Array { items, idx } | NativeIteratorState::String { chars: items, idx } => {
            if *idx < items.len() {
                let item = items[*idx].clone();
                *idx += 1;
                Some(item)
            } else {
                None
            }
        }
        // 惰性数组迭代器由 VM 的 `iterator_next` 处理（要跑 `[[Get]]`）。
        NativeIteratorState::ArrayLike { .. } => None,
        NativeIteratorState::Js { .. } => None,
        NativeIteratorState::Set { set, kind, idx, done } => {
            if *done {
                return None;
            }
            let borrowed = set.borrow();
            let step = borrowed.as_set()
                .and_then(|set| set.entry_from(*idx));
            match step {
                Some((i, value)) => {
                    *idx = i + 1;
                    Some(kind.project(heap, value))
                }
                None => {
                    *done = true;
                    None
                }
            }
        }
        NativeIteratorState::Map { map, kind, idx, done } => {
            if *done {
                return None;
            }
            // The map is borrowed for one step only: whatever runs between two
            // `next()` calls is allowed to mutate it (that is the whole point of
            // a Map iterator being live).
            let borrowed = map.borrow();
            let step = borrowed.as_map()
                .and_then(|map| map.entry_from(*idx));
            match step {
                Some((i, key, value)) => {
                    *idx = i + 1;
                    Some(kind.project(heap, key, value))
                }
                None => {
                    *done = true;
                    None
                }
            }
        }
    }
}

// ─────────────────────────────────────────────────────────
// GC：迭代器的子引用（INV-3）
// ─────────────────────────────────────────────────────────

use crate::vm::gc::{Trace, Worklist};

impl Trace for NativeIteratorState {
    fn trace(&self, out: &mut Worklist) {
        match self {
            NativeIteratorState::Array { items, .. } => items.trace(out),
            // 惰性迭代器握着被迭代的对象本身。
            NativeIteratorState::ArrayLike { source, .. } => source.trace(out),
            NativeIteratorState::String { chars, .. } => chars.trace(out),
            NativeIteratorState::Js { iterator } => iterator.trace(out),
            NativeIteratorState::Map { map, .. } => map.trace(out),
            NativeIteratorState::Set { set, .. } => set.trace(out),
        }
    }
}

impl Trace for NativeIteratorObject {
    fn trace(&self, out: &mut Worklist) {
        self.properties.trace(out);
        // 绝不 panic：正在被可变借用时跳过（INV-5）。
        if let Ok(state) = self.state.try_borrow() {
            state.trace(out);
        }
    }
}
