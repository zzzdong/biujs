//! Proxy 陷阱分派（ES 28.2 / 10.5）。
//!
//!  ─────────────────────────────────────────────────────
//!  Proxy (ES 28.2 / 10.5) — trap dispatch
//!  ─────────────────────────────────────────────────────
//!
//!  The rule every method here leans on is ES 10.5's: an operation whose trap
//!  the handler does not have is *not* an error, it is the same operation on
//!  the target. So each `proxy_*` answers an `Option`: `None` means "forward",
//!  and the caller then does exactly what it would have done for an ordinary
//!  object — which works because `ProxyObject`'s object-layer methods already
//!  forward to the target.
//!
//!  The traps that are *not* here (`ownKeys`, `getOwnPropertyDescriptor`,
//!  `defineProperty`, `getPrototypeOf`, `setPrototypeOf`, `isExtensible`,
//!  `preventExtensions`) are therefore "forward" today: a handler that sets
//!  them is not called. See the batch record in the plan for why.

use std::rc::Rc;

use crate::bytecode::Module;
use crate::vm::gc::{Gc, Heap, Object};
use crate::vm::object::{JSObject, ProxyObject};
use crate::vm::{PropertyDescriptor, PropertyKey, REVOKE_PREFIX, RuntimeError, Value, VM};

impl VM {
    pub(crate) fn is_proxy(value: &Value) -> bool {
        match value {
            Value::Object(obj_ref) => obj_ref.borrow().is_proxy(),
            _ => false,
        }
    }

    /// `[[ProxyTarget]]` and `[[ProxyHandler]]`.
    ///
    /// A revoked proxy throws on *every* operation, trap or not — that is the
    /// whole point of `revoke` (ES 28.2.2.2).
    pub(crate) fn proxy_parts(&self, proxy: &Value, what: &str) -> Result<(Value, Value), RuntimeError> {
        match proxy {
            Value::Object(obj_ref) => {
                let borrowed = obj_ref.borrow();
                match borrowed.as_proxy()
                {
                    Some(p) if !p.revoked => Ok((p.target.clone(), p.handler.clone())),
                    Some(_) => Err(RuntimeError::TypeError(format!(
                        "Cannot perform '{what}' on a proxy that has been revoked"
                    ))),
                    None => Err(RuntimeError::InternalError(
                        "not a proxy object".to_string(),
                    )),
                }
            }
            _ => Err(RuntimeError::InternalError(
                "not a proxy object".to_string(),
            )),
        }
    }

    /// The handler's trap `trap_name`, together with the target and the handler
    /// it must be called on. `None` = the handler has no such trap.
    pub(crate) fn proxy_trap(
        &mut self,
        proxy: &Value,
        trap_name: &str,
        module: &Module,
    ) -> Result<Option<(Value, Value, Value)>, RuntimeError> {
        let (target, handler) = self.proxy_parts(proxy, trap_name)?;
        // Reading the trap is an ordinary `[[Get]]` on the handler: a handler
        // with an accessor for `get` is legal, and only the VM can run it.
        let trap = match &handler {
            Value::Object(_) => {
                {
                    let key = PropertyKey::intern(&mut self.heap, trap_name);
                    self.get_member(&handler, &key, module)?
                }
            }
            _ => Value::Undefined,
        };
        // `GetMethod`: `null` and `undefined` both mean "no trap" — that is why
        // `{ get: null }` is a pass-through rather than an error.
        if trap.is_undefined() || matches!(trap, Value::Null) {
            return Ok(None);
        }
        if !trap.is_callable() {
            return Err(RuntimeError::TypeError(format!(
                "Proxy handler's '{trap_name}' trap is not a function"
            )));
        }
        Ok(Some((target, handler, trap)))
    }

    /// A `PropertyKey` as the value a trap is called with: the key is an
    /// ordinary argument, symbols included.
    pub(crate) fn key_to_value(
        heap: &mut crate::vm::gc::Heap,
        key: &PropertyKey,
    ) -> Value {
        match key {
            PropertyKey::Str(atom) => Value::string(heap.resolve(*atom)),
            PropertyKey::Index(index) => Value::string(&index.to_string()),
            PropertyKey::Symbol(id) => {
                Value::Symbol(Rc::new(crate::vm::value::SymbolData::new(None, *id)))
            }
        }
    }

    /// The target's *own* descriptor for `key`, for the invariant checks below.
    pub(crate) fn proxy_target_descriptor(target: &Value, key: &PropertyKey) -> Option<PropertyDescriptor> {
        match target {
            Value::Object(obj_ref) => obj_ref.borrow().property_get(key),
            _ => None,
        }
    }

    /// The target's own keys, for the `ownKeys` invariants.
    pub(crate) fn proxy_target_keys(target: &Value) -> Vec<PropertyKey> {
        match target {
            Value::Object(obj_ref) => obj_ref.borrow().own_keys(),
            _ => Vec::new(),
        }
    }

    /// `[[Get]]` through a proxy (ES 10.5.8).
    ///
    /// With no trap the operation is the *target's* `[[Get]]`, which is a
    /// recursive call rather than a fallthrough: the target may be a proxy too,
    /// and its own traps have to fire (`get/trap-is-null-target-is-proxy`).
    pub(crate) fn proxy_get(
        &mut self,
        proxy: &Value,
        key: &PropertyKey,
        receiver: &Value,
        module: &Module,
    ) -> Result<Option<Value>, RuntimeError> {
        let Some((target, handler, trap)) = self.proxy_trap(proxy, "get", module)? else {
            return Ok(Some(self.get_with_receiver(
                &self.proxy_parts(proxy, "get")?.0,
                key,
                receiver,
                module,
            )?));
        };
        let key_value = Self::key_to_value(&mut self.heap, key);
        let value = self.invoke(
            &trap,
            handler,
            &[target.clone(), key_value, receiver.clone()],
            module,
        )?;
        // Invariant (ES 10.5.8 step 17): a non-writable, non-configurable own
        // data property of the target cannot be reported as anything else —
        // otherwise `Object.freeze(t)` would be observable as unfrozen.
        if let Some(desc) = Self::proxy_target_descriptor(&target, key) {
            if desc.is_data_descriptor() && !desc.writable && !desc.configurable {
                if !value.strict_eq(&desc.value) {
                    return Err(RuntimeError::TypeError(format!(
                        "'get' on proxy: property '{}' is a read-only and non-configurable data property on the proxy target but the proxy did not return its actual value (expected '{}' but got '{}')",
                        key.display(&self.heap),
                        desc.value.to_js_string_primitive(),
                        value.to_js_string_primitive()
                    )));
                }
            }
        }
        Ok(Some(value))
    }

    /// `[[Set]]` through a proxy (ES 10.5.9), answering whether the write
    /// succeeded.
    ///
    /// The two callers disagree about a falsish trap: an assignment turns it
    /// into a TypeError (the engine has no sloppy mode), while `Reflect.set`
    /// reports it as `false`. So this answers the boolean and lets them decide.
    pub(crate) fn proxy_set(
        &mut self,
        proxy: &Value,
        key: &PropertyKey,
        value: &Value,
        receiver: &Value,
        module: &Module,
    ) -> Result<bool, RuntimeError> {
        let Some((target, handler, trap)) = self.proxy_trap(proxy, "set", module)? else {
            // No trap: `[[Set]]` on the target, receiver included — the target
            // may itself be a proxy, which is why this is a recursive dispatch.
            let target = self.proxy_parts(proxy, "set")?.0;
            return self.set_with_receiver(&target, key, value, receiver, module);
        };
        let key_value = Self::key_to_value(&mut self.heap, key);
        // 不变量必须在 trap 之前采样：trap 自己改了 target 后，事后再读会把
        // 合法修改误判成违规。
        let target_desc = Self::proxy_target_descriptor(&target, key);
        let answer = self.invoke(
            &trap,
            handler,
            &[target.clone(), key_value, value.clone(), receiver.clone()],
            module,
        )?;
        // Invariant (step 21): a non-writable, non-configurable own data
        // property of the target cannot be reported as written.
        if let Some(desc) = target_desc {
            if desc.is_data_descriptor() && !desc.writable && !desc.configurable {
                if !value.strict_eq(&desc.value) {
                    return Err(RuntimeError::TypeError(format!(
                        "'set' on proxy: trap returned truish for property '{}' which exists in the proxy target as a non-configurable and non-writable data property with a different value",
                        key.display(&self.heap)
                    )));
                }
            }
        }
        Ok(answer.to_boolean())
    }

    /// `[[HasProperty]]` through a proxy (ES 10.5.7).
    pub(crate) fn proxy_has(
        &mut self,
        proxy: &Value,
        key: &PropertyKey,
        module: &Module,
    ) -> Result<Option<bool>, RuntimeError> {
        let Some((target, handler, trap)) = self.proxy_trap(proxy, "has", module)? else {
            // No trap: `[[HasProperty]]` on the target — 必须重新做**完整的**
            // `[[HasProperty]]`（target 自身可能还是 Proxy，且它的原型链上也
            // 可能挂着 Proxy），所以这里回到 VM 的链式实现而不是
            // `internal_has_property` 的纯描述符 walk。
            let target = self.proxy_parts(proxy, "has")?.0;
            return match &target {
                Value::Object(obj_ref) => Ok(Some(self.object_has_property(*obj_ref, key, module)?)),
                _ => Ok(Some(false)),
            };
        };
        let key_value = Self::key_to_value(&mut self.heap, key);
        let answer = self
            .invoke(&trap, handler, &[target.clone(), key_value], module)?
            .to_boolean();
        // Invariants (ES 10.5.7): an existing non-configurable property, or any
        // own property of a non-extensible target, cannot be reported absent.
        if !answer {
            let extensible = match &target {
                Value::Object(obj_ref) => obj_ref.borrow().is_extensible(),
                _ => true,
            };
            let desc = Self::proxy_target_descriptor(&target, key);
            let must_report = match &desc {
                Some(desc) => !desc.configurable || !extensible,
                None => false,
            };
            if must_report {
                return Err(RuntimeError::TypeError(format!(
                    "'has' on proxy: trap returned falsish for property '{}' which exists in the proxy target as non-configurable",
                    key.display(&self.heap)
                )));
            }
        }
        Ok(Some(answer))
    }

    /// `[[Delete]]` through a proxy (ES 10.5.10).
    pub(crate) fn proxy_delete(
        &mut self,
        proxy: &Value,
        key: &PropertyKey,
        module: &Module,
    ) -> Result<Option<bool>, RuntimeError> {
        let Some((target, handler, trap)) = self.proxy_trap(proxy, "deleteProperty", module)?
        else {
            // No trap: `[[Delete]]` on the target, which may be a proxy.
            let target = self.proxy_parts(proxy, "deleteProperty")?.0;
            if Self::is_proxy(&target) {
                return self.proxy_delete(&target, key, module);
            }
            return match &target {
                Value::Object(obj_ref) => Ok(Some(
                    crate::vm::prototype::internal_delete(&mut self.heap, *obj_ref, key)
                        .map_err(RuntimeError::TypeError)?,
                )),
                _ => Ok(Some(true)),
            };
        };
        let key_value = Self::key_to_value(&mut self.heap, key);
        let answer = self
            .invoke(&trap, handler, &[target.clone(), key_value], module)?
            .to_boolean();
        // Invariant (ES 10.5.10): a non-configurable own property cannot be
        // reported as deleted. (A *frozen* target's property is covered too:
        // frozen implies non-configurable.)
        if answer {
            if let Some(desc) = Self::proxy_target_descriptor(&target, key) {
                if !desc.configurable {
                    return Err(RuntimeError::TypeError(format!(
                        "'deleteProperty' on proxy: trap returned truish for property '{}' which is non-configurable in the proxy target",
                        key.display(&self.heap)
                    )));
                }
            }
        }
        Ok(Some(answer))
    }

    /// `[[Call]]` through a proxy (ES 10.5.12). `None` = no `apply` trap, which
    /// forwards to calling the *target* with the same `this` and arguments.
    pub(crate) fn proxy_apply(
        &mut self,
        proxy: &Value,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Option<Value>, RuntimeError> {
        let Some((target, handler, trap)) = self.proxy_trap(proxy, "apply", module)? else {
            return Ok(None);
        };
        let list = Value::Object(self.heap.alloc(Object::Array(
            crate::vm::object::ArrayObject::from_vec(args.to_vec()),
        )));
        Ok(Some(self.invoke(
            &trap,
            handler,
            &[target, this.clone(), list],
            module,
        )?))
    }

    pub(crate) fn proxy_construct(
    heap: &mut Heap,
    target: Value,
    handler: Value,
) -> Result<Value, RuntimeError> {
    if !target.is_object() {
        return Err(RuntimeError::TypeError(
            "Cannot create proxy with a non-object as target".to_string(),
        ));
    }
    if !handler.is_object() {
        return Err(RuntimeError::TypeError(
            "Cannot create proxy with a non-object as handler".to_string(),
        ));
    }
    // A proxy has no `[[Prototype]]` of its own: `Object.getPrototypeOf(p)`
    // answers the *target's* (ES 10.5.20). The base therefore only matters once
    // the proxy is revoked — and then every operation throws anyway.
    let proto = heap.realm().prototype("Object");
    Ok(Value::Object(heap.alloc(Object::Proxy(ProxyObject::new(
        target, handler, proto,
    )))))
    }

    /// `[[Construct]]` through a proxy (ES 10.5.13). `None` = no `construct`
    /// trap, which forwards to constructing the *target*.
    pub(crate) fn proxy_construct_trap(
        &mut self,
        proxy: &Value,
        args: &[Value],
        new_target: &Value,
        module: &Module,
    ) -> Result<Option<Value>, RuntimeError> {
        let Some((target, handler, trap)) = self.proxy_trap(proxy, "construct", module)? else {
            return Ok(None);
        };
        let list = Value::Object(self.heap.alloc(Object::Array(
            crate::vm::object::ArrayObject::from_vec(args.to_vec()),
        )));
        let result = self.invoke(&trap, handler, &[target, list, new_target.clone()], module)?;
        // `[[Construct]]` has to answer an object: a trap returning a primitive
        // is a TypeError, not a coercion.
        if !result.is_object() {
            return Err(RuntimeError::TypeError(
                "'construct' on proxy: trap returned a non-object".to_string(),
            ));
        }
        Ok(Some(result))
    }

    /// The traps that hang off `Object.*` / `Reflect.*` instead of an operator:
    /// `[[GetPrototypeOf]]` … `[[DefineOwnProperty]]`. Every one of them takes
    /// the target first, so "the receiver is a proxy" is all it takes to
    /// recognise the call.
    ///
    /// `None` = the ordinary path answers — no such trap, or not a proxy — and
    /// for a proxy that path is the same operation on the target.
    ///
    /// The invariant checks here are the ones a *user* could otherwise break:
    /// without them a proxy could report a frozen target as extensible, or a
    /// non-configurable property as absent.
    pub(crate) fn proxy_static_trap(
        &mut self,
        name: &str,
        args: &[Value],
        module: &Module,
    ) -> Result<Option<Value>, RuntimeError> {
        let trap_name = match name {
            "Object.getPrototypeOf" | "Reflect.getPrototypeOf" => "getPrototypeOf",
            // `Reflect.has` / `Reflect.deleteProperty` are the same two
            // operations the `in` and `delete` operators perform.
            "Reflect.has" => "has",
            "Reflect.deleteProperty" => "deleteProperty",
            "Object.setPrototypeOf" | "Reflect.setPrototypeOf" => "setPrototypeOf",
            "Object.isExtensible" | "Reflect.isExtensible" => "isExtensible",
            "Object.preventExtensions" | "Reflect.preventExtensions" => "preventExtensions",
            "Object.getOwnPropertyDescriptor" | "Reflect.getOwnPropertyDescriptor" => {
                "getOwnPropertyDescriptor"
            }
            // The four "list the keys" operations are one trap.
            "Object.keys"
            | "Object.getOwnPropertyNames"
            | "Object.getOwnPropertySymbols"
            | "Reflect.ownKeys" => "ownKeys",
            "Object.defineProperty" | "Reflect.defineProperty" => "defineProperty",
            _ => return Ok(None),
        };
        let receiver = args.first().cloned().unwrap_or(Value::Undefined);
        if !Self::is_proxy(&receiver) {
            return Ok(None);
        }
        let (target, handler, trap) = match self.proxy_trap(&receiver, trap_name, module)? {
            Some(parts) => parts,
            None => {
                // No trap: the same operation on the target. It is a *recursive*
                // dispatch rather than a fallthrough to the builtin layer, so a
                // target that is itself a proxy still gets its own trap called.
                let target = self.proxy_parts(&receiver, trap_name)?.0;
                if trap_name == "getOwnPropertyDescriptor" {
                    return Ok(Some(
                        crate::vm::algorithms::object::object_get_own_property_descriptor(
                            &mut self.heap,
                            &[target, args.get(1).cloned().unwrap_or(Value::Undefined)],
                        )?,
                    ));
                }
                if !Self::is_proxy(&target) {
                    return Ok(None);
                }
                let mut forwarded = args.to_vec();
                forwarded[0] = target;
                return self.proxy_static_trap(name, &forwarded, module);
            }
        };
        let key = args.get(1).cloned().unwrap_or(Value::Undefined);
        // `Reflect.*` answers a boolean where `Object.*` throws; that is the
        // only difference between the two spellings of the same operation.
        let reflects = name.starts_with("Reflect");
        match trap_name {
            "getPrototypeOf" => {
                let result = self.invoke(&trap, handler, &[target.clone()], module)?;
                if !result.is_object() && !matches!(result, Value::Null) {
                    return Err(RuntimeError::TypeError(
                        "'getPrototypeOf' on proxy: trap returned neither an object nor null"
                            .to_string(),
                    ));
                }
                // ES 10.5.17: a non-extensible target's prototype is whatever it
                // is — the trap may not report a different one.
                if let Value::Object(obj_ref) = &target {
                    if !obj_ref.borrow().is_extensible()
                        && !Self::same_prototype(&obj_ref.borrow().get_prototype(), &result)
                    {
                        return Err(RuntimeError::TypeError(
                            "'getPrototypeOf' on proxy: trap returned a different prototype for a non-extensible target"
                                .to_string(),
                        ));
                    }
                }
                Ok(Some(result))
            }
            "setPrototypeOf" => {
                let proto = key.clone();
                if !proto.is_object() && !matches!(proto, Value::Null) {
                    return Err(RuntimeError::TypeError(
                        "Object prototype may only be an Object or null".to_string(),
                    ));
                }
                let answer = self
                    .invoke(&trap, handler, &[target.clone(), proto.clone()], module)?
                    .to_boolean();
                if answer {
                    // ES 10.5.18: a non-extensible target's prototype cannot be
                    // replaced.
                    if let Value::Object(obj_ref) = &target {
                        if !obj_ref.borrow().is_extensible()
                            && !Self::same_prototype(&obj_ref.borrow().get_prototype(), &proto)
                        {
                            return Err(RuntimeError::TypeError(
                                "'setPrototypeOf' on proxy: trap returned truish for a non-extensible target whose prototype differs"
                                    .to_string(),
                            ));
                        }
                    }
                }
                Ok(Some(Self::proxy_boolean_answer(
                    reflects,
                    answer,
                    receiver,
                    "setPrototypeOf",
                )?))
            }
            "has" => {
                let trap_key = crate::vm::runtime_ops::RuntimeOps::new(self, module).to_property_key(&key)?;
                Ok(Some(Value::Bool(
                    self.proxy_has(&receiver, &trap_key, module)?.unwrap_or(false),
                )))
            }
            "deleteProperty" => {
                let trap_key = crate::vm::runtime_ops::RuntimeOps::new(self, module).to_property_key(&key)?;
                Ok(Some(Value::Bool(
                    self.proxy_delete(&receiver, &trap_key, module)?.unwrap_or(true),
                )))
            }
            "isExtensible" => {
                let answer = self
                    .invoke(&trap, handler, &[target.clone()], module)?
                    .to_boolean();
                // ES 10.5.16: the trap must agree with the target, or
                // `Object.isExtensible` and `preventExtensions` disagree.
                let actual = match &target {
                    Value::Object(obj_ref) => obj_ref.borrow().is_extensible(),
                    _ => false,
                };
                if answer != actual {
                    return Err(RuntimeError::TypeError(format!(
                        "'isExtensible' on proxy: trap result does not reflect extensibility of proxy target (which is '{}')",
                        actual
                    )));
                }
                Ok(Some(Value::Bool(answer)))
            }
            "preventExtensions" => {
                let answer = self
                    .invoke(&trap, handler, &[target.clone()], module)?
                    .to_boolean();
                // ES 10.5.19: reporting success while the target is still
                // extensible would make the two answers contradict each other.
                if answer {
                    if let Value::Object(obj_ref) = &target {
                        if obj_ref.borrow().is_extensible() {
                            return Err(RuntimeError::TypeError(
                                "'preventExtensions' on proxy: trap returned truish but the proxy target is extensible"
                                    .to_string(),
                            ));
                        }
                    }
                }
                Ok(Some(Self::proxy_boolean_answer(
                    reflects,
                    answer,
                    receiver,
                    "preventExtensions",
                )?))
            }
            "getOwnPropertyDescriptor" => {
                let result = self.invoke(&trap, handler, &[target.clone(), key.clone()], module)?;
                let target_desc =
                    Self::proxy_target_descriptor(&target, &crate::vm::runtime_ops::RuntimeOps::new(self, module).to_property_key(&key)?);
                let extensible = match &target {
                    Value::Object(obj_ref) => obj_ref.borrow().is_extensible(),
                    _ => false,
                };
                if !result.is_object() {
                    if !result.is_undefined() {
                        return Err(RuntimeError::TypeError(
                            "'getOwnPropertyDescriptor' on proxy: trap returned neither an object nor undefined"
                                .to_string(),
                        ));
                    }
                    // ES 10.5.5: an existing non-configurable property — or any
                    // own property of a non-extensible target — cannot be
                    // reported as absent.
                    if let Some(desc) = &target_desc {
                        if !desc.configurable || !extensible {
                            return Err(RuntimeError::TypeError(
                                "'getOwnPropertyDescriptor' on proxy: trap returned undefined for a property that is non-configurable in the proxy target"
                                    .to_string(),
                            ));
                        }
                    }
                    return Ok(Some(Value::Undefined));
                }
                // ToPropertyDescriptor 先校验 trap 结果是不是合法描述符。
                let normalized = self.to_property_descriptor(&result, module)?;
                let cfg_key = PropertyKey::well_known("configurable").expect("well-known name");
                let writable_key = PropertyKey::well_known("writable").expect("well-known name");
                let reported_configurable = self.get_member(&result, &cfg_key, module)?.to_boolean();
                let reported_writable = self.get_member(&result, &writable_key, module)?.to_boolean();
                if let Some(desc) = &target_desc {
                    if !desc.configurable {
                        if reported_configurable {
                            return Err(RuntimeError::TypeError(
                                "'getOwnPropertyDescriptor' on proxy: trap reported a non-configurable property as configurable"
                                    .to_string(),
                            ));
                        }
                        // 不可配置且可写的数据属性不能被报告成不可写。
                        if desc.writable && !reported_writable {
                            return Err(RuntimeError::TypeError(
                                "'getOwnPropertyDescriptor' on proxy: trap reported a non-configurable writable property as non-writable"
                                    .to_string(),
                            ));
                        }
                    } else if !reported_configurable {
                        // 可配置 / 不存在的属性不能被报告成不可配置。
                        return Err(RuntimeError::TypeError(
                            "'getOwnPropertyDescriptor' on proxy: trap reported a configurable property as non-configurable"
                                .to_string(),
                        ));
                    }
                } else if !extensible || !reported_configurable {
                    // ES 10.5.5: 不可扩展且 target 没有该属性时，trap 不能
                    // 报告它存在；新增的属性也必须 configurable:false。
                    return Err(RuntimeError::TypeError(
                        "'getOwnPropertyDescriptor' on proxy: trap reported an absent property on a non-extensible target"
                            .to_string(),
                    ));
                }
                let _ = normalized;
                Ok(Some(result))
            }
            "ownKeys" => {
                let result = self.invoke(&trap, handler, &[target.clone()], module)?;
                if !result.is_object() {
                    return Err(RuntimeError::TypeError(
                        "'ownKeys' on proxy: trap result must be an object".to_string(),
                    ));
                }
                // `CreateListFromArrayLike` restricted to strings and symbols.
                let items = self.array_like_elements(&result).ok_or_else(|| {
                    RuntimeError::TypeError(
                        "'ownKeys' on proxy: trap result is not array-like".to_string(),
                    )
                })?;
                let mut keys: Vec<PropertyKey> = Vec::new();
                for item in items {
                    // ES 10.5.11：ownKeys trap 的结果必须是 String / Symbol 的
                    // List；数字等值不做 ToPropertyKey，直接 TypeError。
                    match item {
                        Value::String(text) => {
                            keys.push(PropertyKey::intern(&mut self.heap, &text.to_string_lossy()));
                        }
                        Value::Symbol(sym) => keys.push(PropertyKey::Symbol(sym.id)),
                        _ => {
                            return Err(RuntimeError::TypeError(
                                "'ownKeys' on proxy: trap result contains a key that is neither a string nor a symbol"
                                    .to_string(),
                            ))
                        }
                    }
                }
                let mut seen: Vec<PropertyKey> = Vec::new();
                for key in &keys {
                    if seen.contains(key) {
                        return Err(RuntimeError::TypeError(
                            "'ownKeys' on proxy: trap result contains duplicate entries"
                                .to_string(),
                        ));
                    }
                    seen.push(key.clone());
                }
                let target_keys = Self::proxy_target_keys(&target);
                let extensible = match &target {
                    Value::Object(obj_ref) => obj_ref.borrow().is_extensible(),
                    _ => false,
                };
                for target_key in &target_keys {
                    // ES 10.5.11: every non-configurable own key has to be
                    // reported, and a non-extensible target's keys all are.
                    let required = match Self::proxy_target_descriptor(&target, target_key) {
                        Some(desc) => !desc.configurable,
                        None => false,
                    } || !extensible;
                    if required && !keys.contains(target_key) {
                        return Err(RuntimeError::TypeError(format!(
                            "'ownKeys' on proxy: trap result did not include '{}'",
                            target_key.display(&self.heap)
                        )));
                    }
                }
                if !extensible {
                    // … and a non-extensible target cannot appear to gain keys.
                    for key in &keys {
                        if !target_keys.contains(key) {
                            return Err(RuntimeError::TypeError(
                                "'ownKeys' on proxy: trap result includes a key the non-extensible target does not have"
                                    .to_string(),
                            ));
                        }
                    }
                }
                // Each caller reports a different slice of the same list:
                // `Object.getOwnPropertyNames` strings, `…Symbols` symbols,
                // `Object.keys` the enumerable strings, `Reflect.ownKeys` all.
                let values: Vec<Value> = keys
                    .iter()
                    .filter(|key| match name {
                        "Object.keys" => {
                            !matches!(key, PropertyKey::Symbol(_))
                                && Self::proxy_target_descriptor(&target, key)
                                    .map(|desc| desc.enumerable)
                                    .unwrap_or(false)
                        }
                        "Object.getOwnPropertyNames" => !matches!(key, PropertyKey::Symbol(_)),
                        "Object.getOwnPropertySymbols" => matches!(key, PropertyKey::Symbol(_)),
                        _ => true,
                    })
                    .map(|key| Self::key_to_value(&mut self.heap, key))
                    .collect();
                Ok(Some(Value::Object(self.heap.alloc(Object::Array(
                    crate::vm::object::ArrayObject::from_vec(values),
                )))))
            }
            _ => {
                // `defineProperty`: the descriptor is normalised *before* the
                // trap sees it (ES 10.5.6 step 5) — the trap gets an object
                // built from the descriptor, not the one the caller passed.
                let descriptor =
                    self.to_property_descriptor(args.get(2).unwrap_or(&Value::Undefined), module)?;
                // 不变量必须在调用 trap **之前**采样：trap 自己正常修改了目标
                // 后，事后再读会把它刚写的 non-configurable 当成违规。
                let target_desc = Self::proxy_target_descriptor(
                    &target,
                    &crate::vm::runtime_ops::RuntimeOps::new(self, module).to_property_key(&key)?,
                );
                let extensible = match &target {
                    Value::Object(obj_ref) => obj_ref.borrow().is_extensible(),
                    _ => false,
                };
                let answer = self
                    .invoke(
                        &trap,
                        handler,
                        &[target.clone(), key.clone(), descriptor.clone()],
                        module,
                    )?
                    .to_boolean();
                if answer {
                    // ES 10.5.6 step 20.b: 即便 target 属性当前可配置，Desc
                    // 也不能把它改成不可配置（settingConfigFalse）。
                    let cfg_key = PropertyKey::intern(&mut self.heap, "configurable");
                    let setting_config_false = match self.get_member(&descriptor, &cfg_key, module) {
                        Ok(v) => !v.is_undefined() && !v.to_boolean(),
                        Err(_) => false,
                    };
                    // ES 10.5.6: a non-configurable property cannot be
                    // redefined, and a non-extensible target gains no property.
                    let mut forbidden = match &target_desc {
                        Some(desc) => !desc.configurable,
                        None => !extensible,
                    };
                    // settingConfigFalse 要按 trap **之后**的 target 状态判：
                    // trap 若真的把属性改成了不可配置（Object.freeze/seal 的
                    // 转发 handler），是合法操作；只有 trap 谎报成功才违规。
                    if setting_config_false {
                        let after = Self::proxy_target_descriptor(
                            &target,
                            &crate::vm::runtime_ops::RuntimeOps::new(self, module)
                                .to_property_key(&key)?,
                        );
                        forbidden |= match after {
                            Some(desc) => desc.configurable,
                            None => true,
                        };
                    }
                    if forbidden {
                        return Err(RuntimeError::TypeError(
                            "'defineProperty' on proxy: trap returned truish for a non-configurable property in the proxy target"
                                .to_string(),
                        ));
                    }
                }
                Ok(Some(Self::proxy_boolean_answer(
                    reflects,
                    answer,
                    receiver,
                    "defineProperty",
                )?))
            }
        }
    }

    /// `Object.*` and `Reflect.*` disagree only about *failure*: `Reflect`
    /// answers `false`, `Object` throws.
    pub(crate) fn proxy_boolean_answer(
        reflects: bool,
        answer: bool,
        receiver: Value,
        trap_name: &str,
    ) -> Result<Value, RuntimeError> {
        if reflects || answer {
            return Ok(if reflects {
                Value::Bool(answer)
            } else {
                receiver
            });
        }
        Err(RuntimeError::TypeError(format!(
            "'{trap_name}' on proxy: trap returned falsish"
        )))
    }

    /// Whether a reported prototype is the one the target actually has.
    pub(crate) fn same_prototype(actual: &Option<Gc<Object>>, reported: &Value) -> bool {
        match (actual, reported) {
            (None, Value::Null) => true,
            (Some(a), Value::Object(b)) => Gc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// The `revoke` function of `Proxy.revocable` (ES 28.2.2.2): a native whose
    /// synthetic name carries the id of the proxy it revokes.
    pub(crate) fn make_revoke(&mut self, proxy: Value) -> Value {
        let id = self.next_revoke_id;
        self.next_revoke_id += 1;
        self.revocable_proxies.insert(id, proxy);
        let mut revoke = crate::vm::object::NativeFunctionObject::new(&format!("{REVOKE_PREFIX}{id}"), crate::vm::native::NativeEntry::State(
                crate::vm::native::NativeState::Revoke(id),
            ), 0, format!("{REVOKE_PREFIX}{id}"));
        // A revocation function is *anonymous* (ES 28.2.2.1.1): its `name` is
        // the empty string, not the synthetic name the VM dispatches on.
        let _ = revoke.define_property(
            &mut self.heap,
            PropertyKey::well_known("name").expect("well-known name"),
            PropertyDescriptor {
                value: Value::string(""),
                writable: false,
                enumerable: false,
                configurable: true,
                getter: None,
                setter: None,
            },
        );
        Value::Object(self.heap.alloc(Object::NativeFunction(revoke)))
    }
}
