//! 宿主边界：语言 VM 不默认拥有 I/O 或进程级状态。
//!
//! `Host` 负责安装宿主全局（console 等）与测试能力；语言内建层只安装 ES 对象。

use std::collections::HashMap;

use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::value::Value;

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

    /// test262 的 `$262`：默认宿主不安装，测试宿主才覆盖。
    fn install_test_globals(
        &self,
        _heap: &mut Heap,
        _globals: &mut HashMap<PropertyKey, PropertyDescriptor>,
        _object_proto: Gc<Object>,
    ) {
    }
}

/// 默认宿主：CLI / test262 与库嵌入共用同一份实现。
pub struct StdHost;

impl Host for StdHost {}

/// test262 runner 专用宿主：额外安装 `$262.detachArrayBuffer`。
pub struct Test262Host;

impl Host for Test262Host {
    fn install_test_globals(
        &self,
        heap: &mut Heap,
        globals: &mut HashMap<PropertyKey, PropertyDescriptor>,
        object_proto: Gc<Object>,
    ) {
        use crate::vm::native::VmSlot;
        use crate::vm::object::{NativeFunctionObject, OrdinaryObject};

        let detach = Value::Object(heap.alloc(Object::NativeFunction(
            NativeFunctionObject::new(
                "$262.detachArrayBuffer",
                VmSlot::DetachArrayBufferHost.entry(),
                0,
                "detachArrayBuffer",
            ),
        )));
        let mut host = OrdinaryObject::with_optional_prototype(Some(object_proto));
        let key = PropertyKey::intern(heap, "detachArrayBuffer");
        let _ = host.define_property(
            heap,
            key,
            PropertyDescriptor::data_descriptor(detach),
        );
        let host_val = Value::Object(heap.alloc(Object::Ordinary(host)));
        globals.insert(
            PropertyKey::intern(heap, "$262"),
            crate::vm::convert::method_descriptor(host_val),
        );
    }
}
