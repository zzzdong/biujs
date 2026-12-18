//! The observable RegExp protocol (ES 22.2).
//!
//! RegExp is a protocol-heavy built-in: construction, `exec`, the four
//! `@@match` / `@@search` / `@@split` / `@@replace` methods, and the string
//! methods that delegate to them all have observable `Get`, conversion and
//! invocation order.  They therefore live together in the VM layer instead of
//! being split between a heap-only builtin and a shape-based approximation.

use crate::bytecode::Module;
use crate::vm::gc::Object;
use crate::vm::native::RegExpOp;
use crate::vm::object::{ArrayObject, JSObject};
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::regexp_flags::RegExpFlags;
use crate::vm::regex_translate::{Captures, CompiledRegex};
use crate::vm::runtime_ops::RuntimeOps;
use crate::vm::wtf8::Wtf8Buf;
use crate::vm::{RuntimeError, Value, VM};

const LAST_INDEX: &str = "lastIndex";

impl VM {
    /// `RegExp(pattern, flags)` and `new RegExp(pattern, flags)`.
    ///
    /// `new_target` is `None` for a call without `new`; in that case the
    /// intrinsic prototype is used.  For a construct, the prototype is read
    /// through `[[Get]]` from the actual new target, so subclasses and
    /// accessor-bearing new targets are observable.
    pub(crate) fn regexp_construct(
        &mut self,
        args: &[Value],
        new_target: Option<&Value>,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let pattern = args.first().cloned().unwrap_or(Value::Undefined);
        let flags_argument = args.get(1).cloned();

        let pattern_is_regexp = is_regexp(self, &pattern, module)?;
        // The call form (`RegExp(pattern)`, without `new`) returns the
        // original object when its `constructor` is the active RegExp
        // function.  The construct form always allocates a fresh object.
        if new_target.is_none()
            && pattern_is_regexp
            && matches!(flags_argument, None | Some(Value::Undefined))
        {
            let constructor = self.get_member(
                &pattern,
                &PropertyKey::well_known("constructor").expect("constructor is well-known"),
                module,
            )?;
            let intrinsic = self.intrinsic_regexp(module)?;
            if same_value(&constructor, &intrinsic) {
                return Ok(pattern);
            }
        }
        let (source, flags_text) = if pattern_is_regexp {
            let source_value = self.get_member(
                &pattern,
                &PropertyKey::well_known("source").expect("source is well-known"),
                module,
            )?;
            let flags_value = match &flags_argument {
                None | Some(Value::Undefined) => self.get_member(
                    &pattern,
                    &PropertyKey::well_known("flags").expect("flags is well-known"),
                    module,
                )?,
                Some(value) => {
                    let mut ops = RuntimeOps::new(self, module);
                    Value::string_from_wtf8(ops.to_string_wtf8(value)?)
                }
            };
            // Both observable Gets happen before either value is validated.  A
            // throwing `flags` getter must not be hidden by an unrelated
            // `source` type error.
            let source = match &source_value {
                Value::String(text) => text.to_string_lossy().into_owned(),
                _ => {
                    return Err(RuntimeError::TypeError(
                        "RegExp source must be a string".to_string(),
                    ));
                }
            };
            let flags = match &flags_value {
                Value::String(text) => text.to_string_lossy().into_owned(),
                _ => {
                    return Err(RuntimeError::TypeError(
                        "RegExp flags must be a string".to_string(),
                    ));
                }
            };
            (source, flags)
        } else {
            let source = if pattern.is_undefined() {
                String::new()
            } else {
                let mut ops = RuntimeOps::new(self, module);
                ops.to_string(&pattern)?
            };
            let flags = match &flags_argument {
                None | Some(Value::Undefined) => String::new(),
                Some(value) => {
                    let mut ops = RuntimeOps::new(self, module);
                    ops.to_string(value)?
                }
            };
            (source, flags)
        };

        // GetPrototypeFromConstructor runs after pattern/flag conversion and
        // before allocation.  A `newTarget.prototype` accessor is therefore
        // observable in the right order.
        let intrinsic = self.builtin_proto("RegExp");
        let prototype = match new_target {
            Some(target) => {
                let value = self.get_member(
                    target,
                    &PropertyKey::well_known("prototype").expect("prototype is well-known"),
                    module,
                )?;
                if value.is_object() {
                    value.as_object().expect("checked object")
                } else {
                    intrinsic
                }
            }
            None => intrinsic,
        };

        // RegExpInitialize validates the flags after the new-target prototype
        // lookup, so an invalid flag does not hide an observable prototype
        // getter.
        let flags = RegExpFlags::parse(&flags_text).map_err(RuntimeError::SyntaxError)?;

        let regexp = crate::vm::object::RegExpObject::new(source, flags, Some(prototype))
            .map_err(RuntimeError::SyntaxError)?;
        Ok(Value::Object(self.heap.alloc(Object::RegExp(regexp))))
    }

    /// `RegExpCreate(pattern, flags)` with the intrinsic prototype.
    pub(crate) fn regexp_create(
        &mut self,
        pattern: &Value,
        flags: &str,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let source = if pattern.is_undefined() {
            String::new()
        } else {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string(pattern)?
        };
        let flags = RegExpFlags::parse(flags).map_err(RuntimeError::SyntaxError)?;
        let prototype = self.builtin_proto("RegExp");
        let regexp = crate::vm::object::RegExpObject::new(source, flags, Some(prototype))
            .map_err(RuntimeError::SyntaxError)?;
        Ok(Value::Object(self.heap.alloc(Object::RegExp(regexp))))
    }

    /// The single entry point for `RegExp.prototype` methods and protocols.
    pub(crate) fn regexp_proto_host(
        &mut self,
        op: RegExpOp,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        match op {
            RegExpOp::Test => self.regexp_test(this, args, module),
            RegExpOp::Exec => self.regexp_builtin_exec(this, args, module),
            RegExpOp::ToString => self.regexp_to_string(this, module),
            RegExpOp::GetSource => self.regexp_get_source(this),
            RegExpOp::GetFlags => self.regexp_get_flags(this, module),
            RegExpOp::GetGlobal => self.regexp_get_flag(this, RegExpFlag::Global),
            RegExpOp::GetIgnoreCase => self.regexp_get_flag(this, RegExpFlag::IgnoreCase),
            RegExpOp::GetMultiline => self.regexp_get_flag(this, RegExpFlag::Multiline),
            RegExpOp::GetSticky => self.regexp_get_flag(this, RegExpFlag::Sticky),
            RegExpOp::GetUnicode => self.regexp_get_flag(this, RegExpFlag::Unicode),
            RegExpOp::GetDotAll => self.regexp_get_flag(this, RegExpFlag::DotAll),
            RegExpOp::Match => self.regexp_symbol_match(this, args, module),
            RegExpOp::Replace => self.regexp_symbol_replace(this, args, module),
            RegExpOp::Search => self.regexp_symbol_search(this, args, module),
            RegExpOp::Split => self.regexp_symbol_split(this, args, module),
        }
    }

    /// `RegExp.prototype.test`.
    fn regexp_test(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        crate::vm::convert::require_object_coercible(this)?;
        let input = args.first().cloned().unwrap_or(Value::Undefined);
        let text = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(&input)?
        };
        let result = self.regexp_exec_abstract(this, Value::string_from_wtf8(text), module)?;
        if !result.is_object() && !result.is_null() {
            return Err(RuntimeError::TypeError(
                "RegExp exec method must return an object".to_string(),
            ));
        }
        Ok(Value::Bool(!result.is_null()))
    }

    /// `RegExpBuiltinExec`: the matcher installed in a RegExp object.
    fn regexp_builtin_exec(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        crate::vm::convert::require_object_coercible(this)?;
        let input = args.first().cloned().unwrap_or(Value::Undefined);
        let text = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(&input)?
        };
        let (compiled, flags) = self.regexp_internal_state(this)?;

        let last_index_key = PropertyKey::well_known(LAST_INDEX).expect("lastIndex is well-known");
        let previous_last_index = self.get_member(this, &last_index_key, module)?;
        let previous_last_index = self.to_length(&previous_last_index, module)?;

        // RegExpBuiltinExec rejects a lastIndex beyond the input before it
        // asks the matcher.  Without this boundary an empty pattern would
        // match forever at the end of the string.
        if (flags.global() || flags.sticky())
            && previous_last_index > text.len_units() as u64
        {
            if flags.global() || flags.sticky() {
                self.set_member(this, last_index_key, Value::Number(0.0), module)?;
            }
            return Ok(Value::Null);
        }

        let matcher_text = text.to_string_lossy().into_owned();
        let start_index = if flags.global() || flags.sticky() {
            previous_last_index as usize
        } else {
            0
        };
        let start_byte = utf16_to_byte_offset(&matcher_text, start_index)
            .unwrap_or(matcher_text.len());
        let captures = compiled.captures_at(&matcher_text, start_byte);
        let Some(captures) = captures else {
            if flags.global() || flags.sticky() {
                self.set_member(this, last_index_key, Value::Number(0.0), module)?;
            }
            return Ok(Value::Null);
        };
        let whole = captures.get(0).expect("a match implies group 0");
        if flags.sticky() && whole.start() != start_byte {
            self.set_member(this, last_index_key, Value::Number(0.0), module)?;
            return Ok(Value::Null);
        }

        if flags.global() || flags.sticky() {
            let end = byte_to_utf16_offset(&matcher_text, whole.end());
            self.set_member(this, last_index_key, Value::Number(end as f64), module)?;
        }
        Ok(self.regexp_match_array(&captures, &text, &matcher_text))
    }

    /// `RegExpExec`: call an observable `exec` override, otherwise use the
    /// matcher installed in the receiver.
    fn regexp_exec_abstract(
        &mut self,
        this: &Value,
        input: Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let exec_key = PropertyKey::intern(&mut self.heap, "exec");
        let exec = self.get_member(this, &exec_key, module)?;
        if exec.is_callable() {
            let result = self.invoke(&exec, this.clone(), &[input], module)?;
            if !result.is_object() && !result.is_null() {
                return Err(RuntimeError::TypeError(
                    "RegExp exec method must return an object or null".to_string(),
                ));
            }
            return Ok(result);
        }
        if !crate::vm::exotic::regexp::is_regexp_receiver(this) {
            return Err(RuntimeError::TypeError(
                "RegExp method called on an incompatible receiver".to_string(),
            ));
        }
        self.regexp_builtin_exec(this, &[input], module)
    }

    fn regexp_match_array(
        &mut self,
        captures: &Captures<'_>,
        input: &Wtf8Buf,
        matcher_text: &str,
    ) -> Value {
        let mut elements = Vec::with_capacity(captures.len());
        for index in 0..captures.len() {
            elements.push(match captures.get(index) {
                Some(part) => Value::string(part.as_str()),
                None => Value::Undefined,
            });
        }
        let mut array = ArrayObject::from_vec(elements);
        let index = captures
            .get(0)
            .map(|part| byte_to_utf16_offset(matcher_text, part.start()))
            .unwrap_or(0);
        for (name, value) in [
            ("index", Value::Number(index as f64)),
            ("input", Value::string_from_wtf8(input.clone())),
        ] {
            let key = PropertyKey::well_known(name).expect("match property is well-known");
            let _ = array.define_property(
                &mut self.heap,
                key,
                PropertyDescriptor {
                    value,
                    writable: true,
                    enumerable: true,
                    configurable: true,
                    getter: None,
                    setter: None,
                },
            );
        }
        Value::Object(self.heap.alloc(Object::Array(array)))
    }

    /// `RegExp.prototype.toString`.
    fn regexp_to_string(
        &mut self,
        this: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        if !this.is_object() {
            return Err(RuntimeError::TypeError(
                "RegExp.prototype.toString called on a non-object".to_string(),
            ));
        }
        let source = self.get_member(
            this,
            &PropertyKey::well_known("source").expect("source is well-known"),
            module,
        )?;
        let flags = self.get_member(
            this,
            &PropertyKey::well_known("flags").expect("flags is well-known"),
            module,
        )?;
        let source = match source {
            Value::String(text) => text.to_string_lossy().into_owned(),
            _ => {
                return Err(RuntimeError::TypeError(
                    "RegExp source must be a string".to_string(),
                ));
            }
        };
        let flags = match flags {
            Value::String(text) => text.to_string_lossy().into_owned(),
            _ => {
                return Err(RuntimeError::TypeError(
                    "RegExp flags must be a string".to_string(),
                ));
            }
        };
        Ok(Value::string(&format!("/{source}/{flags}")))
    }

    /// `get RegExp.prototype.source`.
    fn regexp_get_source(&mut self, this: &Value) -> Result<Value, RuntimeError> {
        if self.is_intrinsic_regexp_prototype(this) {
            return Ok(Value::string("(?:)"));
        }
        let source = self.regexp_internal_source(this)?;
        if source.is_empty() {
            return Ok(Value::string("(?:)"));
        }
        Ok(Value::string(&escape_source(&source)))
    }

    /// `get RegExp.prototype.flags`.
    fn regexp_get_flags(
        &mut self,
        this: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        if !this.is_object() {
            return Err(RuntimeError::TypeError(
                "RegExp getter called on a non-object".to_string(),
            ));
        }
        let mut flags = String::new();
        for (name, flag) in [
            ("global", 'g'),
            ("ignoreCase", 'i'),
            ("multiline", 'm'),
            ("dotAll", 's'),
            ("unicode", 'u'),
            ("sticky", 'y'),
        ] {
            let key = PropertyKey::intern(&mut self.heap, name);
            let value = self.get_member(this, &key, module)?;
            if value.to_boolean() {
                flags.push(flag);
            }
        }
        Ok(Value::string(&flags))
    }

    fn regexp_get_flag(&mut self, this: &Value, flag: RegExpFlag) -> Result<Value, RuntimeError> {
        if self.is_intrinsic_regexp_prototype(this) {
            return Ok(Value::Undefined);
        }
        let flags = self.regexp_internal_flags(this)?;
        Ok(Value::Bool(match flag {
            RegExpFlag::Global => flags.global(),
            RegExpFlag::IgnoreCase => flags.ignore_case(),
            RegExpFlag::Multiline => flags.multiline(),
            RegExpFlag::Sticky => flags.sticky(),
            RegExpFlag::Unicode => flags.unicode(),
            RegExpFlag::DotAll => flags.dot_all(),
        }))
    }

    fn regexp_internal_source(&self, this: &Value) -> Result<String, RuntimeError> {
        let Value::Object(object) = this else {
            return Err(RuntimeError::TypeError(
                "RegExp getter called on a non-object".to_string(),
            ));
        };
        let borrowed = object.borrow();
        let regexp = borrowed.as_regexp().ok_or_else(|| {
            RuntimeError::TypeError("RegExp getter called on an incompatible receiver".to_string())
        })?;
        Ok(regexp.source.clone())
    }

    fn is_intrinsic_regexp_prototype(&self, this: &Value) -> bool {
        let Value::Object(object) = this else {
            return false;
        };
        crate::vm::gc::Gc::ptr_eq(object, &self.builtin_proto("RegExp"))
    }

    fn regexp_internal_flags(&self, this: &Value) -> Result<RegExpFlags, RuntimeError> {
        let Value::Object(object) = this else {
            return Err(RuntimeError::TypeError(
                "RegExp getter called on a non-object".to_string(),
            ));
        };
        let borrowed = object.borrow();
        let regexp = borrowed.as_regexp().ok_or_else(|| {
            RuntimeError::TypeError("RegExp getter called on an incompatible receiver".to_string())
        })?;
        Ok(regexp.flags)
    }

    fn regexp_internal_state(
        &self,
        this: &Value,
    ) -> Result<(CompiledRegex, RegExpFlags), RuntimeError> {
        let Value::Object(object) = this else {
            return Err(RuntimeError::TypeError(
                "RegExp method called on a non-object".to_string(),
            ));
        };
        let borrowed = object.borrow();
        let regexp = borrowed.as_regexp().ok_or_else(|| {
            RuntimeError::TypeError("RegExp method called on an incompatible receiver".to_string())
        })?;
        Ok((regexp.compiled.clone(), regexp.flags))
    }

    /// `RegExp.prototype[Symbol.match]`.
    fn regexp_symbol_match(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        if !this.is_object() {
            return Err(RuntimeError::TypeError(
                "RegExp.prototype[Symbol.match] called on a non-object".to_string(),
            ));
        }
        let input = args.first().cloned().unwrap_or(Value::Undefined);
        let text = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(&input)?
        };
        let flags = self.regexp_flags_text(this, module)?;
        let global = flags.contains('g');
        let full_unicode = flags.contains('u');
        let text_value = Value::string_from_wtf8(text.clone());

        if !global {
            return self.regexp_exec_abstract(this, text_value, module);
        }

        let last_index_key = PropertyKey::well_known(LAST_INDEX).expect("lastIndex is well-known");
        self.set_member(this, last_index_key, Value::Number(0.0), module)?;

        let mut matches = Vec::new();
        loop {
            let result = self.regexp_exec_abstract(this, text_value.clone(), module)?;
            if result.is_null() {
                if matches.is_empty() {
                    return Ok(Value::Null);
                }
                break;
            }
            if !result.is_object() {
                return Err(RuntimeError::TypeError(
                    "RegExp exec method must return an object or null".to_string(),
                ));
            }
            let matched_value = self.get_member(
                &result,
                &PropertyKey::from_index(0),
                module,
            )?;
            let matched = {
                let mut ops = RuntimeOps::new(self, module);
                ops.to_string_wtf8(&matched_value)?
            };
            matches.push(Value::string_from_wtf8(matched.clone()));

            if matched.is_empty() {
                // Advance from the regexp's current `lastIndex`, not from the
                // result's `index`: a user-supplied `exec` is allowed to omit
                // `index`, and the protocol's progress guarantee comes from
                // `lastIndex`.
                let position_value = self.get_member(
                    this,
                    &last_index_key,
                    module,
                )?;
                let position = self.to_length(&position_value, module)? as usize;
                let next = advance_string_index(&text, position, full_unicode);
                self.set_member(this, last_index_key, Value::Number(next as f64), module)?;
            }
        }
        Ok(self.regexp_array(matches))
    }

    /// `RegExp.prototype[Symbol.search]`.
    fn regexp_symbol_search(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        if !this.is_object() {
            return Err(RuntimeError::TypeError(
                "RegExp.prototype[Symbol.search] called on a non-object".to_string(),
            ));
        }
        let input = args.first().cloned().unwrap_or(Value::Undefined);
        let text = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(&input)?
        };
        let last_index_key = PropertyKey::well_known(LAST_INDEX).expect("lastIndex is well-known");
        let previous = self.get_member(this, &last_index_key, module)?;
        if !same_value(&previous, &Value::Number(0.0)) {
            self.set_member(this, last_index_key, Value::Number(0.0), module)?;
        }
        let result = self.regexp_exec_abstract(
            this,
            Value::string_from_wtf8(text),
            module,
        )?;
        let current = self.get_member(this, &last_index_key, module)?;
        if !same_value(&current, &previous) {
            self.set_member(this, last_index_key, previous, module)?;
        }
        if result.is_null() {
            return Ok(Value::Number(-1.0));
        }
        let index = self.get_member(
            &result,
            &PropertyKey::well_known("index").expect("index is well-known"),
            module,
        )?;
        Ok(Value::Number(self.to_length(&index, module)? as f64))
    }

    /// `RegExp.prototype[Symbol.split]`.
    fn regexp_symbol_split(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        if !this.is_object() {
            return Err(RuntimeError::TypeError(
                "RegExp.prototype[Symbol.split] called on a non-object".to_string(),
            ));
        }
        let input = args.first().cloned().unwrap_or(Value::Undefined);
        let text = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(&input)?
        };
        let flags = self.regexp_flags_text(this, module)?;
        let full_unicode = flags.contains('u');
        let constructor = self.regexp_species_constructor(this, module)?;
        let new_flags = if flags.contains('y') {
            flags.clone()
        } else {
            format!("{flags}y")
        };
        let splitter = self.construct(
            &constructor,
            &[
                this.clone(),
                Value::string(&new_flags),
            ],
            module,
        )?;

        let limit_value = args.get(1).cloned().unwrap_or(Value::Undefined);
        let limit = if limit_value.is_undefined() {
            u32::MAX
        } else {
            self.to_uint32(&limit_value, module)?
        };
        let mut output = Vec::new();
        if limit == 0 {
            return Ok(self.regexp_array(output));
        }

        let size = text.len_units();
        let last_index_key = PropertyKey::well_known(LAST_INDEX).expect("lastIndex is well-known");
        if size == 0 {
            self.set_member(&splitter, last_index_key, Value::Number(0.0), module)?;
            let result = self.regexp_exec_abstract(
                &splitter,
                Value::string_from_wtf8(text.clone()),
                module,
            )?;
            return Ok(if result.is_null() {
                self.regexp_array(vec![Value::string_from_wtf8(text)])
            } else {
                self.regexp_array(Vec::new())
            });
        }
        let mut p = 0usize;
        let mut q = 0usize;
        while q < size {
            self.set_member(&splitter, last_index_key, Value::Number(q as f64), module)?;
            let result = self.regexp_exec_abstract(
                &splitter,
                Value::string_from_wtf8(text.clone()),
                module,
            )?;
            if result.is_null() {
                q = advance_string_index(&text, q, full_unicode);
                continue;
            }
            if !result.is_object() {
                return Err(RuntimeError::TypeError(
                    "RegExp exec method must return an object or null".to_string(),
                ));
            }
            // The split algorithm uses the matcher's `lastIndex` (the end of
            // the sticky match), not the result's `index` (its start).
            let end_value = self.get_member(&splitter, &last_index_key, module)?;
            let mut e = self.to_length(&end_value, module)? as usize;
            if e > size {
                e = size;
            }
            if e == p {
                // A zero-width match contributes neither a substring nor a
                // capture; advance one code point and try again.
                q = advance_string_index(&text, q, full_unicode);
                continue;
            }
            if e > p {
                output.push(Value::string_from_wtf8(text.slice_units(p, q)));
                if output.len() as u32 >= limit {
                    return Ok(self.regexp_array(output));
                }
                p = e;
            }

            let length_value = self.get_member(
                &result,
                &PropertyKey::well_known("length").expect("length is well-known"),
                module,
            )?;
            let capture_count = self
                .to_length(&length_value, module)?
                .saturating_sub(1);
            for capture_index in 1..=capture_count {
                let key = PropertyKey::element(&mut self.heap, capture_index);
                let capture = self.get_member(&result, &key, module)?;
                if capture.is_undefined() {
                    output.push(Value::Undefined);
                } else {
                    let mut ops = RuntimeOps::new(self, module);
                    output.push(Value::string_from_wtf8(ops.to_string_wtf8(&capture)?));
                }
                if output.len() as u32 >= limit {
                    return Ok(self.regexp_array(output));
                }
            }
            q = p;
        }
        output.push(Value::string_from_wtf8(text.slice_units(p, size)));
        Ok(self.regexp_array(output))
    }

    /// `RegExp.prototype[Symbol.replace]`.
    fn regexp_symbol_replace(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        if !this.is_object() {
            return Err(RuntimeError::TypeError(
                "RegExp.prototype[Symbol.replace] called on a non-object".to_string(),
            ));
        }
        let input = args.first().cloned().unwrap_or(Value::Undefined);
        let text = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(&input)?
        };
        let flags = self.regexp_flags_text(this, module)?;
        let global = flags.contains('g');
        let full_unicode = flags.contains('u');
        let replace_value = args.get(1).cloned().unwrap_or(Value::Undefined);
        let functional = replace_value.is_callable();
        let replacement_text = if functional {
            None
        } else {
            let mut ops = RuntimeOps::new(self, module);
            Some(ops.to_string_wtf8(&replace_value)?)
        };

        let last_index_key = PropertyKey::well_known(LAST_INDEX).expect("lastIndex is well-known");
        if global {
            self.set_member(this, last_index_key, Value::Number(0.0), module)?;
        }

        let mut replacements: Vec<Replacement> = Vec::new();
        loop {
            let result = self.regexp_exec_abstract(
                this,
                Value::string_from_wtf8(text.clone()),
                module,
            )?;
            if result.is_null() {
                break;
            }
            if !result.is_object() {
                return Err(RuntimeError::TypeError(
                    "RegExp exec method must return an object or null".to_string(),
                ));
            }

            let length_value = self.get_member(
                &result,
                &PropertyKey::well_known("length").expect("length is well-known"),
                module,
            )?;
            let capture_count = self
                .to_length(&length_value, module)?
                .saturating_sub(1);
            let matched_value = self.get_member(
                &result,
                &PropertyKey::from_index(0),
                module,
            )?;
            let matched = {
                let mut ops = RuntimeOps::new(self, module);
                ops.to_string_wtf8(&matched_value)?
            };
            let index_value = self.get_member(
                &result,
                &PropertyKey::well_known("index").expect("index is well-known"),
                module,
            )?;
            let position = self.to_integer(&index_value, module)?.max(0) as usize;

            let mut captures = Vec::with_capacity(capture_count as usize);
            for capture_index in 1..=capture_count {
                let key = PropertyKey::element(&mut self.heap, capture_index);
                let capture = self.get_member(&result, &key, module)?;
                if capture.is_undefined() {
                    captures.push(None);
                } else {
                    let mut ops = RuntimeOps::new(self, module);
                    captures.push(Some(ops.to_string_wtf8(&capture)?));
                }
            }

            let replacement = if functional {
                let mut call_args = Vec::with_capacity(captures.len() + 3);
                call_args.push(Value::string_from_wtf8(matched.clone()));
                for capture in &captures {
                    call_args.push(match capture {
                        Some(text) => Value::string_from_wtf8(text.clone()),
                        None => Value::Undefined,
                    });
                }
                call_args.push(Value::Number(position as f64));
                call_args.push(Value::string_from_wtf8(text.clone()));
                let replaced = self.invoke(&replace_value, Value::Undefined, &call_args, module)?;
                let mut ops = RuntimeOps::new(self, module);
                ops.to_string_wtf8(&replaced)?
            } else {
                get_substitution(
                    replacement_text.as_ref().expect("non-functional replacement"),
                    &matched,
                    &captures,
                    position,
                    &text,
                )
            };

            let end = position + matched.len_units();
            replacements.push(Replacement {
                position,
                end,
                text: replacement,
            });
            if !global {
                break;
            }
            if matched.is_empty() {
                let last_index_value = self.get_member(this, &last_index_key, module)?;
                let this_index = self.to_length(&last_index_value, module)? as usize;
                let next = advance_string_index(&text, this_index, full_unicode);
                self.set_member(this, last_index_key, Value::Number(next as f64), module)?;
            }
        }

        let mut output = Wtf8Buf::empty();
        let mut next_source_position = 0usize;
        for replacement in replacements {
            if replacement.position < next_source_position {
                // A misbehaving custom `exec` moved the match backwards.
                // The specification ignores that substitution.
                continue;
            }
            if next_source_position < replacement.position {
                output.push_wtf8(&text.slice_units(next_source_position, replacement.position));
            }
            output.push_wtf8(&replacement.text);
            next_source_position = replacement.end.max(next_source_position);
        }
        if next_source_position < text.len_units() {
            output.push_wtf8(&text.slice_units(next_source_position, text.len_units()));
        }
        Ok(Value::string_from_wtf8(output))
    }

    /// `String.prototype.match`.
    pub(crate) fn string_match(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        crate::vm::convert::require_object_coercible(this)?;
        let search = args.first().cloned().unwrap_or(Value::Undefined);
        if search.is_object() {
            let matcher = self.get_member(
                &search,
                &crate::vm::symbols::match_symbol_key(),
                module,
            )?;
            // GetMethod treats null like undefined.  A present but non-callable
            // method is a TypeError; a missing/null method falls back to
            // RegExpCreate.
            if !matcher.is_undefined() && !matcher.is_null() {
                if !matcher.is_callable() {
                    return Err(RuntimeError::TypeError(
                        "String.prototype.match protocol method is not callable".to_string(),
                    ));
                }
                let text = {
                    let mut ops = RuntimeOps::new(self, module);
                    ops.to_string_wtf8(this)?
                };
                return self.invoke(
                    &matcher,
                    search,
                    &[Value::string_from_wtf8(text)],
                    module,
                );
            }
        }
        let text = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(this)?
        };
        let regexp = self.regexp_create(&search, "", module)?;
        let matcher = self.get_member(
            &regexp,
            &crate::vm::symbols::match_symbol_key(),
            module,
        )?;
        self.invoke(
            &matcher,
            regexp,
            &[Value::string_from_wtf8(text)],
            module,
        )
    }

    /// `String.prototype.search`.
    pub(crate) fn string_search(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        crate::vm::convert::require_object_coercible(this)?;
        let search = args.first().cloned().unwrap_or(Value::Undefined);
        if search.is_object() {
            let searcher = self.get_member(
                &search,
                &crate::vm::symbols::search_symbol_key(),
                module,
            )?;
            if !searcher.is_undefined() && !searcher.is_null() {
                if !searcher.is_callable() {
                    return Err(RuntimeError::TypeError(
                        "String.prototype.search protocol method is not callable".to_string(),
                    ));
                }
                let text = {
                    let mut ops = RuntimeOps::new(self, module);
                    ops.to_string_wtf8(this)?
                };
                return self.invoke(
                    &searcher,
                    search,
                    &[Value::string_from_wtf8(text)],
                    module,
                );
            }
        }
        let text = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(this)?
        };
        let regexp = self.regexp_create(&search, "", module)?;
        let searcher = self.get_member(
            &regexp,
            &crate::vm::symbols::search_symbol_key(),
            module,
        )?;
        self.invoke(
            &searcher,
            regexp,
            &[Value::string_from_wtf8(text)],
            module,
        )
    }

    /// `String.prototype.replace`.
    pub(crate) fn string_replace(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        crate::vm::convert::require_object_coercible(this)?;
        let search = args.first().cloned().unwrap_or(Value::Undefined);
        let replace_value = args.get(1).cloned().unwrap_or(Value::Undefined);

        if search.is_object() {
            let replacer = self.get_member(
                &search,
                &crate::vm::symbols::replace_symbol_key(),
                module,
            )?;
            // GetMethod treats null like undefined.  Only a present,
            // non-callable method is an error; a missing/null method falls
            // back to literal string search.
            if !replacer.is_undefined() && !replacer.is_null() {
                if !replacer.is_callable() {
                    return Err(RuntimeError::TypeError(
                        "String.prototype.replace protocol method is not callable".to_string(),
                    ));
                }
                let functional = replace_value.is_callable();
                let replace_value = if functional {
                    replace_value
                } else {
                    let mut ops = RuntimeOps::new(self, module);
                    Value::string_from_wtf8(ops.to_string_wtf8(&replace_value)?)
                };
                let text = {
                    let mut ops = RuntimeOps::new(self, module);
                    ops.to_string_wtf8(this)?
                };
                return self.invoke(
                    &replacer,
                    search,
                    &[Value::string_from_wtf8(text), replace_value],
                    module,
                );
            }
        }

        // An object without `@@replace` falls back to a string search.  The
        // receiver and search value are converted before the replacement, which
        // is observable when either conversion throws.
        let text = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(this)?
        };
        let needle = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(&search)?
        };
        let functional = replace_value.is_callable();
        let replace_value = if functional {
            replace_value
        } else {
            let mut ops = RuntimeOps::new(self, module);
            Value::string_from_wtf8(ops.to_string_wtf8(&replace_value)?)
        };
        let mut matches = Vec::new();
        if needle.is_empty() {
            matches.push((0usize, 0usize));
        } else {
            let from = 0usize;
            while let Some(at) = text.find_units(&needle, from) {
                let end = at + needle.len_units();
                matches.push((at, end));
                // `String.prototype.replace` replaces the first occurrence;
                // `replaceAll` has its own all-occurrences path.
                break;
            }
        }
        let mut output = Wtf8Buf::empty();
        let mut last = 0usize;
        for (start, end) in matches {
            output.push_wtf8(&text.slice_units(last, start));
            let replacement = if functional {
                let call_args = vec![
                    Value::string_from_wtf8(text.slice_units(start, end)),
                    Value::Number(start as f64),
                    Value::string_from_wtf8(text.clone()),
                ];
                let replaced = self.invoke(&replace_value, Value::Undefined, &call_args, module)?;
                let mut ops = RuntimeOps::new(self, module);
                ops.to_string_wtf8(&replaced)?
            } else {
                match &replace_value {
                    Value::String(replacement) => (**replacement).clone(),
                    _ => unreachable!("non-functional replacement was converted to a string"),
                }
            };
            output.push_wtf8(&replacement);
            last = end;
        }
        output.push_wtf8(&text.slice_units(last, text.len_units()));
        Ok(Value::string_from_wtf8(output))
    }

    /// `String.prototype.replaceAll`.
    ///
    /// This method is later than the ES2015 target, but the realm already
    /// exposes it and the string-only path is shared with `replace`.
    pub(crate) fn string_replace_all(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        crate::vm::convert::require_object_coercible(this)?;
        let search = args.first().cloned().unwrap_or(Value::Undefined);
        let replace_value = args.get(1).cloned().unwrap_or(Value::Undefined);
        let functional = replace_value.is_callable();
        let replacement_text = if functional {
            None
        } else {
            let mut ops = RuntimeOps::new(self, module);
            Some(ops.to_string_wtf8(&replace_value)?)
        };
        let text = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(this)?
        };

        if search.is_object() {
            let replacer = self.get_member(
                &search,
                &crate::vm::symbols::replace_symbol_key(),
                module,
            )?;
            if !replacer.is_undefined() && !replacer.is_null() {
                if !replacer.is_callable() {
                    return Err(RuntimeError::TypeError(
                        "String.prototype.replaceAll protocol method is not callable".to_string(),
                    ));
                }
                return self.invoke(
                    &replacer,
                    search,
                    &[Value::string_from_wtf8(text), replace_value],
                    module,
                );
            }
        }

        let needle = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(&search)?
        };
        let length = text.len_units();
        let mut matches = Vec::new();
        if needle.is_empty() {
            for at in 0..=length {
                matches.push((at, at));
            }
        } else {
            let mut from = 0usize;
            while let Some(at) = text.find_units(&needle, from) {
                let end = at + needle.len_units();
                matches.push((at, end));
                from = end;
            }
        }

        let mut output = Wtf8Buf::empty();
        let mut last = 0usize;
        for (start, end) in matches {
            output.push_wtf8(&text.slice_units(last, start));
            let replacement = if let Some(replacement) = &replacement_text {
                replacement.clone()
            } else {
                let call_args = vec![
                    Value::string_from_wtf8(text.slice_units(start, end)),
                    Value::Number(start as f64),
                    Value::string_from_wtf8(text.clone()),
                ];
                let replaced = self.invoke(&replace_value, Value::Undefined, &call_args, module)?;
                let mut ops = RuntimeOps::new(self, module);
                ops.to_string_wtf8(&replaced)?
            };
            output.push_wtf8(&replacement);
            last = end;
        }
        output.push_wtf8(&text.slice_units(last, length));
        Ok(Value::string_from_wtf8(output))
    }

    /// `String.prototype.split`.
    pub(crate) fn string_split(
        &mut self,
        this: &Value,
        args: &[Value],
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        crate::vm::convert::require_object_coercible(this)?;
        let separator = args.first().cloned().unwrap_or(Value::Undefined);
        let separator_is_undefined = separator.is_undefined();
        let limit_value = args.get(1).cloned().unwrap_or(Value::Undefined);

        if separator.is_object() {
            let splitter = self.get_member(
                &separator,
                &crate::vm::symbols::split_symbol_key(),
                module,
            )?;
            if !splitter.is_undefined() && !splitter.is_null() {
                if !splitter.is_callable() {
                    return Err(RuntimeError::TypeError(
                        "String.prototype.split protocol method is not callable".to_string(),
                    ));
                }
                return self.invoke(
                    &splitter,
                    separator,
                    &[this.clone(), limit_value.clone()],
                    module,
                );
            }
        }

        let text = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(this)?
        };
        let limit = if limit_value.is_undefined() {
            u32::MAX
        } else {
            self.to_uint32(&limit_value, module)?
        };

        let separator = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_string_wtf8(&separator)?
        };
        if limit == 0 {
            return Ok(self.regexp_array(Vec::new()));
        }

        if separator_is_undefined {
            return Ok(self.regexp_array(vec![Value::string_from_wtf8(text)]));
        }
        let parts = crate::vm::algorithms::string::split_wtf8(&text, &separator, limit)
            .into_iter()
            .map(Value::string_from_wtf8)
            .collect();
        Ok(self.regexp_array(parts))
    }

    fn regexp_flags_text(
        &mut self,
        this: &Value,
        module: &Module,
    ) -> Result<String, RuntimeError> {
        let value = self.get_member(
            this,
            &PropertyKey::well_known("flags").expect("flags is well-known"),
            module,
        )?;
        let mut ops = RuntimeOps::new(self, module);
        ops.to_string(&value)
    }

    /// `SpeciesConstructor(this, %RegExp%)`.
    fn regexp_species_constructor(
        &mut self,
        this: &Value,
        module: &Module,
    ) -> Result<Value, RuntimeError> {
        let default = self.intrinsic_regexp(module)?;
        let constructor = self.get_member(
            this,
            &PropertyKey::well_known("constructor").expect("constructor is well-known"),
            module,
        )?;
        let constructor = match constructor {
            Value::Undefined => return Ok(default),
            Value::Object(_) => constructor,
            _ => {
                return Err(RuntimeError::TypeError(
                    "RegExp species constructor is not an object".to_string(),
                ));
            }
        };
        let species = self.get_member(
            &constructor,
            &crate::vm::symbols::species_symbol_key(),
            module,
        )?;
        if species.is_undefined() || species.is_null() {
            return Ok(default);
        }
        if !self.is_constructor(&species, module) {
            return Err(RuntimeError::TypeError(
                "RegExp species constructor is not a constructor".to_string(),
            ));
        }
        Ok(species)
    }

    fn intrinsic_regexp(&mut self, _module: &Module) -> Result<Value, RuntimeError> {
        let constructor = self
            .heap
            .realm()
            .intrinsic("RegExp")
            .expect("the RegExp constructor is installed");
        Ok(Value::Object(constructor))
    }

    fn regexp_array(&mut self, values: Vec<Value>) -> Value {
        Value::Object(
            self.heap
                .alloc(Object::Array(ArrayObject::from_vec(values))),
        )
    }

    fn to_length(&mut self, value: &Value, module: &Module) -> Result<u64, RuntimeError> {
        let number = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_number(value)?
        };
        Ok(crate::vm::convert::to_length_from_number(number))
    }

    fn to_integer(&mut self, value: &Value, module: &Module) -> Result<i64, RuntimeError> {
        let number = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_number(value)?
        };
        Ok(crate::vm::convert::to_integer_or_infinity_throwing(Some(
            &Value::Number(number),
        ))?)
    }

    fn to_uint32(&mut self, value: &Value, module: &Module) -> Result<u32, RuntimeError> {
        let number = {
            let mut ops = RuntimeOps::new(self, module);
            ops.to_number(value)?
        };
        Ok(crate::vm::convert::to_uint32(number))
    }
}

/// ES 7.2.8 `IsRegExp`.
pub(crate) fn is_regexp(
    vm: &mut VM,
    value: &Value,
    module: &Module,
) -> Result<bool, RuntimeError> {
    if !value.is_object() {
        return Ok(false);
    }
    let matcher = vm.get_member(
        value,
        &crate::vm::symbols::match_symbol_key(),
        module,
    )?;
    if !matcher.is_undefined() {
        return Ok(matcher.to_boolean());
    }
    Ok(crate::vm::exotic::regexp::is_regexp_receiver(value))
}

#[derive(Clone, Copy)]
enum RegExpFlag {
    Global,
    IgnoreCase,
    Multiline,
    Sticky,
    Unicode,
    DotAll,
}

struct Replacement {
    position: usize,
    end: usize,
    text: Wtf8Buf,
}

/// `AdvanceStringIndex` (ES 21.2.5.10).
fn advance_string_index(text: &Wtf8Buf, index: usize, unicode: bool) -> usize {
    let units: Vec<u16> = text.units().collect();
    if !unicode {
        return index + 1;
    }
    if index + 1 >= units.len() {
        return index + 1;
    }
    if unicode
        && (0xD800..=0xDBFF).contains(&units[index])
        && (0xDC00..=0xDFFF).contains(&units[index + 1])
    {
        index + 2
    } else {
        index + 1
    }
}

/// Convert a UTF-16 code-unit offset to a UTF-8 byte offset.  A position in
/// the middle of a surrogate pair cannot be represented by Rust's `str`; the
/// nearest preceding boundary is used and the difference is a documented
/// limitation of the current regex backend.
fn utf16_to_byte_offset(text: &str, unit_offset: usize) -> Option<usize> {
    if unit_offset == 0 {
        return Some(0);
    }
    let mut units = 0usize;
    for (byte, ch) in text.char_indices() {
        let width = ch.len_utf16();
        if units + width > unit_offset {
            // The requested code-unit index is inside a surrogate pair.  Rust
            // can only match whole scalar values, so advance past the pair;
            // returning the preceding boundary would make `lastIndex` move
            // backwards and let a global match repeat forever.
            return Some(byte + ch.len_utf8());
        }
        units += width;
        if units == unit_offset {
            return Some(byte + ch.len_utf8());
        }
    }
    (units == unit_offset).then_some(text.len())
}

fn byte_to_utf16_offset(text: &str, byte_offset: usize) -> usize {
    text[..byte_offset.min(text.len())].encode_utf16().count()
}

/// ES `SameValue`, including the distinction between `+0` and `-0`.
fn same_value(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => {
            if left.is_nan() || right.is_nan() {
                left.is_nan() && right.is_nan()
            } else if *left == 0.0 && *right == 0.0 {
                left.is_sign_positive() == right.is_sign_positive()
            } else {
                left == right
            }
        }
        _ => left.strict_eq(right),
    }
}

/// `EscapeRegExpPattern` (ES 21.2.5.13).
fn escape_source(source: &str) -> String {
    let mut escaped = String::with_capacity(source.len());
    for ch in source.chars() {
        match ch {
            '/' => escaped.push_str("\\/"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\u{2028}' => escaped.push_str("\\u2028"),
            '\u{2029}' => escaped.push_str("\\u2029"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// `GetSubstitution` (ES 21.2.5.8).
fn get_substitution(
    template: &Wtf8Buf,
    matched: &Wtf8Buf,
    captures: &[Option<Wtf8Buf>],
    position: usize,
    input: &Wtf8Buf,
) -> Wtf8Buf {
    let template_units: Vec<u16> = template.units().collect();
    let input_units: Vec<u16> = input.units().collect();
    let matched_units: Vec<u16> = matched.units().collect();
    let mut output = Wtf8Buf::empty();
    let mut index = 0usize;
    while index < template_units.len() {
        let unit = template_units[index];
        if unit != b'$' as u16 || index + 1 >= template_units.len() {
            output.push_unit(unit);
            index += 1;
            continue;
        }
        let next = template_units[index + 1];
        match next as u8 {
            b'$' => {
                output.push_unit(b'$' as u16);
                index += 2;
            }
            b'&' => {
                for unit in &matched_units {
                    output.push_unit(*unit);
                }
                index += 2;
            }
            b'`' => {
                for unit in input_units.iter().take(position) {
                    output.push_unit(*unit);
                }
                index += 2;
            }
            b'\'' => {
                let suffix_start = (position + matched_units.len()).min(input_units.len());
                for unit in input_units.iter().skip(suffix_start) {
                    output.push_unit(*unit);
                }
                index += 2;
            }
            digit if digit.is_ascii_digit() => {
                let one = (digit - b'0') as usize;
                let two = template_units.get(index + 2).copied().and_then(|second| {
                    let second = second as u8;
                    second.is_ascii_digit().then_some(one * 10 + (second - b'0') as usize)
                });
                let selected_two = two.filter(|number| (1..=captures.len()).contains(number));
                let capture_index = selected_two.or_else(|| {
                    (1..=captures.len())
                        .contains(&one)
                        .then_some(one)
                });
                if let Some(capture_index) = capture_index {
                    if let Some(Some(capture)) = captures.get(capture_index - 1) {
                        for unit in capture.units() {
                            output.push_unit(unit);
                        }
                    }
                    index += if selected_two.is_some() { 3 } else { 2 };
                } else {
                    output.push_unit(unit);
                    index += 1;
                }
            }
            _ => {
                output.push_unit(unit);
                index += 1;
            }
        }
    }
    output
}
