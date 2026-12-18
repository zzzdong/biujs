//! B7：RegExp JS→Rust 翻译层（主计划 §9）。

use crate::helpers::{eval_bool, eval_js, eval_string};

#[test]
fn acceptance_probe() {
    assert!(eval_bool("/./.test(\"a\")"));
    assert!(eval_bool("/[^a]/.test(\"b\")"));
    assert!(eval_bool("/\\D/.test(\"x\")"));
    assert!(!eval_bool("/\\d/.test(\"٥\")"));
    assert!(eval_bool("/\\s/.test(\"\\uFEFF\")"));
    assert!(eval_bool("/^b$/m.test(\"a\\nb\")"));
    assert_eq!(
        eval_string("(function(){ try { new RegExp('['); return 'no' } catch (e) { return e.name } })()"),
        "SyntaxError"
    );
}

#[test]
fn dot_and_dot_all() {
    assert!(!eval_bool("/./.test(\"\\n\")"));
    assert!(eval_bool("/./s.test(\"\\n\")"));
}

#[test]
fn ascii_shorthands() {
    assert!(eval_bool("/\\w/.test(\"A\")"));
    assert!(!eval_bool("/\\w/.test(\"é\")"));
    assert!(eval_bool("/\\W/.test(\"é\")"));
    assert!(eval_bool("/\\S/.test(\"x\")"));
}

#[test]
fn unsupported_syntax_throws_syntax_error() {
    for pattern in [r"(?<n>a)", r"\p{L}"] {
        let script = format!(
            "(function(){{ try {{ new RegExp({:?}); return 'no' }} catch (e) {{ return e.name }} }})()",
            pattern
        );
        assert_eq!(eval_string(&script), "SyntaxError", "pattern={pattern}");
    }
}

#[test]
fn backreferences_work() {
    // 有效的后向引用能够匹配。
    assert!(eval_bool("/^(a+)\\1*$/.test('aaaa')"));
    assert!(!eval_bool("/^(a+)\\1*$/.test('aaaab')"));

    // 后向引用语义。
    assert!(eval_bool("/(a)\\1/.test('aa')"));
    assert!(!eval_bool("/(a)\\1/.test('ab')"));

    // u 模式下越界的十进制转义抛出 SyntaxError。
    assert_eq!(
        eval_string(r#"(function(){ try { new RegExp("\\1", "u"); return 'ok' } catch (e) { return e.name } })()"#),
        "SyntaxError"
    );

    // 非 u 模式下的八进制转义 \1 不抛出。
    assert_eq!(
        eval_string(r#"(function(){ try { new RegExp("\\1"); return 'ok' } catch (e) { return e.name } })()"#),
        "ok"
    );
}

#[test]
fn regexp_literal_early_error() {
    // 字面量在编译期被拒绝，整个脚本都不执行。
    assert!(
        eval_js("var marker = 1; /(?<=a)/;").is_err(),
        "不支持的语法应触发 Early Error"
    );
    // 同样的模式走构造器是在运行时抛 SyntaxError。
    assert_eq!(
        eval_string("(function(){ try { new RegExp('(?<=a)'); return 'no' } catch (e) { return e.name } })()"),
        "SyntaxError"
    );
}

#[test]
fn lookahead_is_es2015_syntax() {
    assert!(eval_bool("/a(?=b)/.test('ab')"));
    assert!(!eval_bool("/a(?=b)/.test('ac')"));
}

#[test]
fn global_and_sticky_still_work() {
    assert_eq!(
        eval_string("'a1b2'.match(/\\d/g).join(',')"),
        "1,2"
    );
    assert!(eval_bool("(function(){ var re=/a/g; re.lastIndex=2; return !re.test('ba') && re.lastIndex===0 })()"));
}

#[test]
fn escapes_are_normalised() {
    assert!(eval_bool("/\\x41/.test('A')"));
    assert!(eval_bool("/\\u0061/.test('a')"));
    assert!(eval_bool("/\\cA/.test('\\x01')"));
    assert!(eval_bool("/\\0/.test('\\x00')"));
}

#[test]
fn regexp_instance_has_only_last_index_as_an_own_property() {
    assert_eq!(
        eval_string(
            "(function(){ var d=Object.getOwnPropertyDescriptor(/a/g,'lastIndex'); \
             return String(d.value)+','+d.writable+','+d.enumerable+','+d.configurable; })()"
        ),
        "0,true,false,false"
    );
    assert_eq!(
        eval_string("Object.getOwnPropertyNames(/a/g).join(',')"),
        "lastIndex"
    );
    assert_eq!(
        eval_string(
            "(function(){ var r=/a/g; var deleted=delete r.lastIndex; \
             return String(deleted)+','+Object.prototype.hasOwnProperty.call(r,'lastIndex'); })()"
        ),
        "false,true"
    );
    assert_eq!(
        eval_string(
            "(function(){ var d=Object.getOwnPropertyDescriptor(new RegExp(''),'lastIndex'); \
             return String(d.value)+','+d.writable+','+d.enumerable+','+d.configurable; })()"
        ),
        "0,true,false,false"
    );
    assert_eq!(
        eval_string(
            "(function(){ var r=new RegExp(''); r.lastIndex=3; \
             var d=Object.getOwnPropertyDescriptor(r,'lastIndex'); \
             return String(d.value)+','+d.writable+','+d.enumerable+','+d.configurable; })()"
        ),
        "3,true,false,false"
    );
}

#[test]
fn regexp_prototype_getters_have_distinct_brand_behaviour() {
    assert_eq!(eval_string("String(RegExp.prototype.source)"), "(?:)");
    assert_eq!(eval_string("String(RegExp.prototype.flags)"), "");
    assert_eq!(eval_string("String(RegExp.prototype.global)"), "undefined");
    assert_eq!(eval_string("/a/gi.flags"), "gi");
    assert_eq!(eval_string("/a/gi.global + ',' + /a/gi.ignoreCase"), "true,true");
    assert_eq!(
        eval_string(
            "(function(){ try { Object.getOwnPropertyDescriptor(RegExp.prototype,'source').get.call({}); \
             return 'no'; } catch (e) { return e.name; } })()"
        ),
        "TypeError"
    );
    assert_eq!(
        eval_string(
            "Object.getOwnPropertyDescriptor(RegExp.prototype,'flags').get.call({global:'x'})"
        ),
        "g"
    );
}

#[test]
fn regexp_like_constructor_reads_source_and_flags() {
    assert_eq!(
        eval_string(
            "(function(){ var o={source:'source text',flags:'i'}; o[Symbol.match]=true; \
             var r=new RegExp(o); return r.source+','+r.flags; })()"
        ),
        "source text,i"
    );
    assert!(
        eval_bool(
            "(function(){ var o={constructor:RegExp,source:'x',flags:''}; o[Symbol.match]=true; \
             return RegExp(o)===o; })()"
        )
    );
}

#[test]
fn regexp_exec_uses_observable_last_index_and_input_conversion() {
    assert_eq!(
        eval_string(
            "(function(){ var r=/a/g; r.lastIndex={valueOf:function(){return 1;}}; \
             var m=r.exec('baa'); return m.index+','+m.input+','+r.lastIndex; })()"
        ),
        "1,baa,2"
    );
    assert_eq!(
        eval_string(
            "(function(){ try { /a/.exec({toString:function(){throw {message:'boom'};}}); \
             return 'no'; } catch (e) { return e.message; } })()"
        ),
        "boom"
    );
}

#[test]
fn regexp_symbol_protocols_honor_custom_exec_and_species() {
    assert_eq!(
        eval_string(
            "(function(){ var r=/a/; r.exec=function(){ return {0:'x',index:1,length:1}; }; \
             return r[Symbol.match]('abc')[0]; })()"
        ),
        "x"
    );
    assert_eq!(
        eval_string("'a1b2'.split(/(\\d)/).join('|')"),
        "a|1|b|2|"
    );
    assert_eq!(
        eval_string("'a1b2'.replace(/(\\d)/g, function(m,d){ return '['+d+']'; })"),
        "a[1]b[2]"
    );
}
