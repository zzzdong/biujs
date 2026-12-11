pub(crate) mod function;
pub(crate) mod global;
pub(crate) mod json;
pub(crate) mod object;
pub(crate) mod string;

/// VM 与 builtins 共享的容量上限：防止 `length` 直接触发无界分配。
pub const MAX_MATERIALIZED_LEN: usize = 1 << 20;

/// 构造器函数上的类标记（内部使用，JS 不可见）。
pub const CLASS_CTOR_FLAG: &str = "__isClassCtor__";
