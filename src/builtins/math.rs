use std::cell::RefCell;
use std::rc::Rc;

use crate::RuntimeError;
use crate::vm::gc::{Heap, Object};
use crate::vm::native::{NativeEntry, VmImpl};
use crate::vm::object::{JSObject, NativeFunctionObject, OrdinaryObject};
use crate::vm::property::{PropertyDescriptor, PropertyKey};
use crate::vm::runtime_ops::RuntimeOps;
use crate::vm::value::Value;

/// Build the `Math` namespace object.
///
/// `Math` is a plain object (not a constructor); each of its methods is a
/// `NativeFunctionObject` that carries **its own implementation** — the
/// dispatch name exists only so `Function.prototype.toString` and `name` can
/// report it.
pub fn create_math_object(heap: &mut Heap) -> Value {
    let mut math = OrdinaryObject::new();
    // `Math` inherits from `Object.prototype` like any other object: without
    // this it had no `hasOwnProperty` / `toString` / `valueOf` at all
    // (`Math.hasOwnProperty("PI")` was `undefined`).
    if let Some(object_proto) = super::wrapper_prototype(heap, "Object") {
        math.set_prototype(Some(object_proto));
    }

    // 每个方法一条记录：名字 + 实现。实现是 `fn` 指针（非捕获闭包），
    // 所以「是哪个方法」由**注册**决定一次，调用点不再解析字符串。
    // B1：所有 `Math` 方法的参数转换都走 RuntimeOps（ToNumber 会执行用户
    // `valueOf` / `toString`），不再用 Value 上的不可重入 `_primitive` 版本。
    let methods: &[(&str, usize, VmImpl)] = &[
        ("abs", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::abs)),
        ("acos", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::acos)),
        ("acosh", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::acosh)),
        ("asin", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::asin)),
        ("asinh", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::asinh)),
        ("atan", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::atan)),
        ("atanh", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::atanh)),
        ("cbrt", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::cbrt)),
        ("ceil", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::ceil)),
        ("cos", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::cos)),
        ("cosh", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::cosh)),
        ("exp", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::exp)),
        ("expm1", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::exp_m1)),
        ("floor", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::floor)),
        ("log", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::ln)),
        ("log10", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::log10)),
        ("log1p", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::ln_1p)),
        ("log2", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::log2)),
        ("sin", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::sin)),
        ("sinh", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::sinh)),
        ("sqrt", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::sqrt)),
        ("tan", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::tan)),
        ("tanh", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::tanh)),
        ("trunc", 1, |vm, _t, a, m| unary(&mut ops(vm, m), a, f64::trunc)),
        ("round", 1, |vm, _t, a, m| {
            Ok(Value::Number(js_round(to_arg(&mut ops(vm, m), a, 0)?)))
        }),
        ("fround", 1, |vm, _t, a, m| {
            Ok(Value::Number(to_arg(&mut ops(vm, m), a, 0)? as f32 as f64))
        }),
        ("sign", 1, |vm, _t, a, m| {
            Ok(Value::Number(js_sign(to_arg(&mut ops(vm, m), a, 0)?)))
        }),
        ("clz32", 1, |vm, _t, a, m| {
            let n = crate::vm::to_uint32(to_arg(&mut ops(vm, m), a, 0)?);
            Ok(Value::Number(n.leading_zeros() as f64))
        }),
        ("imul", 2, |vm, _t, a, m| {
            let x = crate::vm::to_int32(to_arg(&mut ops(vm, m), a, 0)?);
            let y = crate::vm::to_int32(to_arg(&mut ops(vm, m), a, 1)?);
            Ok(Value::Number(x.wrapping_mul(y) as f64))
        }),
        ("atan2", 2, |vm, _t, a, m| {
            let mut o = ops(vm, m);
            Ok(Value::Number(
                to_arg(&mut o, a, 0)?.atan2(to_arg(&mut o, a, 1)?),
            ))
        }),
        ("pow", 2, |vm, _t, a, m| {
            let mut o = ops(vm, m);
            Ok(Value::Number(js_pow(
                to_arg(&mut o, a, 0)?,
                to_arg(&mut o, a, 1)?,
            )))
        }),
        ("max", 2, |vm, _t, a, m| Ok(Value::Number(js_max(&mut ops(vm, m), a)?))),
        ("min", 2, |vm, _t, a, m| Ok(Value::Number(js_min(&mut ops(vm, m), a)?))),
        ("hypot", 2, |vm, _t, a, m| Ok(Value::Number(js_hypot(&mut ops(vm, m), a)?))),
        ("random", 0, |_vm, _t, _a, _m| Ok(Value::Number(pseudo_random()))),
    ];
    // Built-in methods are writable, non-enumerable and configurable (ES 17).
    for (name, length, entry) in methods {
        let key = PropertyKey::intern(heap, name);
        let value = super::method_descriptor(Value::Object(heap.alloc(
            Object::NativeFunction(
                NativeFunctionObject::new(&format!("Math.{name}"), NativeEntry::Vm(*entry), *length, name.to_string()),
            ),
        )));
        let _ = math.define_property(heap, key, value);
    }

    let constants: [(&str, f64); 8] = [
        ("E", std::f64::consts::E),
        ("LN10", std::f64::consts::LN_10),
        ("LN2", std::f64::consts::LN_2),
        ("LOG10E", std::f64::consts::LOG10_E),
        ("LOG2E", std::f64::consts::LOG2_E),
        ("PI", std::f64::consts::PI),
        ("SQRT1_2", std::f64::consts::FRAC_1_SQRT_2),
        ("SQRT2", std::f64::consts::SQRT_2),
    ];
    // `Math` constants are read-only, non-enumerable, non-configurable.
    for (name, value) in constants {
        let key = PropertyKey::intern(heap, name);

        let _ = math.define_property(heap, key,
            super::constant_descriptor(Value::Number(value)),
        );
    }

    // `Math[Symbol.toStringTag] === "Math"` (ES 20.2.2.36):
    // `Object.prototype.toString.call(Math)` must be `"[object Math]"`, which is
    // what the `Array.prototype` generics assert when they are applied to it.
    let _ = math.define_property(
        heap,
        super::to_string_tag_symbol_key(),
        PropertyDescriptor {
            value: Value::string("Math"),
            writable: false,
            enumerable: false,
            configurable: true,
            getter: None,
            setter: None,
        },
    );

    Value::Object(heap.alloc(Object::Ordinary(math)))
}

/// 构造可重入转换入口：VM 与当前 Module 都由 `VmImpl` 提供。
fn ops<'vm, 'm>(vm: &'vm mut crate::vm::VM, module: &'m crate::bytecode::Module) -> RuntimeOps<'vm, 'm> {
    RuntimeOps::new(vm, module)
}

/// `ToNumber` of the `i`-th argument; a missing argument is `NaN` (ES 20.2.2.x).
fn to_arg(ops: &mut RuntimeOps<'_, '_>, args: &[Value], i: usize) -> Result<f64, RuntimeError> {
    match args.get(i) {
        Some(v) => ops.to_number(v),
        None => Ok(f64::NAN),
    }
}

/// 一元数学方法：`Math.<name>(x)` ⇒ `f(ToNumber(x))`。
fn unary(
    ops: &mut RuntimeOps<'_, '_>,
    args: &[Value],
    f: fn(f64) -> f64,
) -> Result<Value, RuntimeError> {
    Ok(Value::Number(f(to_arg(ops, args, 0)?)))
}

/// ES `Math.sign`: keeps `±0` and `NaN` as they are.
fn js_sign(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        x
    } else {
        x.signum()
    }
}

/// ES `Math.max`: `NaN` wins; `-0` loses to `+0`.
fn js_max(ops: &mut RuntimeOps<'_, '_>, args: &[Value]) -> Result<f64, RuntimeError> {
    // ES 20.2.2.24：先把**所有**参数 ToNumber（valueOf 可观察），再取最大值。
    let coerced = args
        .iter()
        .map(|v| ops.to_number(v))
        .collect::<Result<Vec<f64>, _>>()?;
    let mut best = f64::NEG_INFINITY;
    for n in coerced {
        if n.is_nan() {
            return Ok(f64::NAN);
        }
        if n > best || (n == 0.0 && best == 0.0 && n.is_sign_positive()) {
            best = n;
        }
    }
    Ok(best)
}

/// ES `Math.min`: `NaN` wins; `+0` loses to `-0`.
fn js_min(ops: &mut RuntimeOps<'_, '_>, args: &[Value]) -> Result<f64, RuntimeError> {
    let coerced = args
        .iter()
        .map(|v| ops.to_number(v))
        .collect::<Result<Vec<f64>, _>>()?;
    let mut best = f64::INFINITY;
    for n in coerced {
        if n.is_nan() {
            return Ok(f64::NAN);
        }
        if n < best || (n == 0.0 && best == 0.0 && n.is_sign_negative()) {
            best = n;
        }
    }
    Ok(best)
}

/// ES `Math.hypot`: an infinity wins over everything, including `NaN`.
fn js_hypot(ops: &mut RuntimeOps<'_, '_>, args: &[Value]) -> Result<f64, RuntimeError> {
    // 同样先完成全部 ToNumber，再检查 infinity（abrupt 转换必须传播）。
    let coerced = args
        .iter()
        .map(|v| ops.to_number(v))
        .collect::<Result<Vec<f64>, _>>()?;
    let mut sum = 0.0f64;
    for n in coerced {
        if n.is_infinite() {
            return Ok(f64::INFINITY);
        }
        sum += n * n;
    }
    Ok(sum.sqrt())
}

/// ES `Math.round`: halves round toward `+∞` (and `-0.5` → `-0`).
fn js_round(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x == 0.0 {
        return x;
    }
    // |x| >= 2^52 时 f64 已无小数位，原样返回（也覆盖 test262 的大奇数检查）。
    if x.abs() >= 4_503_599_627_370_496.0 {
        return x;
    }
    // 不用 x+0.5：0.5-EPSILON/4 会在加法中舍入成 1.0，错误地得到 1。
    // |x| < 2^52 时 floor(x) 是精确的，x-floor(x) 保留真实小数部分。
    let lower = x.floor();
    let fraction = x - lower;
    let rounded = if fraction >= 0.5 { lower + 1.0 } else { lower };
    if rounded == 0.0 && x < 0.0 {
        -0.0
    } else {
        rounded
    }
}

/// ES `Math.pow` differs from Rust for `|base| == 1` with an infinite exponent.
fn js_pow(base: f64, exponent: f64) -> f64 {
    if exponent.is_nan() {
        return f64::NAN;
    }
    if exponent == 0.0 {
        return 1.0;
    }
    if base.abs() == 1.0 && exponent.is_infinite() {
        return f64::NAN;
    }
    base.powf(exponent)
}

/// Deterministic, dependency-free PRNG (xorshift64*).
///
/// `Math.random` must not be relied upon for statistics by the conformance
/// suite, but it should at least be cheap, in [0, 1), and reproducible.
fn pseudo_random() -> f64 {
    use std::cell::Cell;
    thread_local! {
        static STATE: Cell<u64> = const { Cell::new(0x2545_F491_4F6C_DD1D) };
    }
    STATE.with(|state| {
        let mut x = state.get();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        state.set(x);
        let bits = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        // 53 significand bits → [0, 1).
        (bits >> 11) as f64 / (1u64 << 53) as f64
    })
}
