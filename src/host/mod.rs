//! 宿主边界：语言 VM 不默认拥有 I/O 或进程级状态。
//!
//! `Host` 负责安装宿主全局（console 等）与测试能力；语言内建层只安装 ES 对象。

use std::collections::HashMap;

use crate::vm::gc::Heap;
use crate::vm::property::{PropertyDescriptor, PropertyKey};

mod console;

/// 嵌入方提供的宿主能力。默认实现只安装日常调试用的 `console`。
pub trait Host {
    fn install_globals(
        &self,
        heap: &mut Heap,
        globals: &mut HashMap<PropertyKey, PropertyDescriptor>,
    ) {
        let console = console::create_console_object(heap);
        globals.insert(
            PropertyKey::intern(heap, "console"),
            crate::vm::convert::method_descriptor(console),
        );
    }
}

/// 默认宿主：CLI / test262 与库嵌入共用同一份实现。
pub struct StdHost;

impl Host for StdHost {}
