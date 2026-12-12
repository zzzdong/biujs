//! ES6 Module 边界。
//!
//! 当前引擎只执行单文件脚本；`import` / module loader 尚不支持。这里显式
//! 返回 `NotImplemented`，不再保留会让人误以为可用的空壳。

use crate::RuntimeError;

///  module specifier 解析与加载。当前明确不支持。
pub fn load(_specifier: &str) -> Result<(), RuntimeError> {
    Err(RuntimeError::NotImplemented(
        "ES6 module loading is not implemented".to_string(),
    ))
}
