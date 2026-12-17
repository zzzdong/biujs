//! Feature integration tests for biujs
//!
//! Each sub-module targets a specific family of JavaScript language features.
//! Helper functions for running JS and inspecting results are in `helpers`.

pub mod helpers;

#[path = "features/arithmetic_comparison.rs"]
mod arithmetic_comparison;
#[path = "features/array_methods.rs"]
mod array_methods;
#[path = "features/array_live_iteration.rs"]
mod array_live_iteration;
#[path = "features/array_read_methods.rs"]
mod array_read_methods;
#[path = "features/array_species.rs"]
mod array_species;
#[path = "features/b1_reentrant_conversion.rs"]
mod b1_reentrant_conversion;
#[path = "features/b2_iterator_close.rs"]
mod b2_iterator_close;
#[path = "features/b3_slice_undefined.rs"]
mod b3_slice_undefined;
#[path = "features/b4_class_semantics.rs"]
mod b4_class_semantics;
#[path = "features/b5_catch_scope.rs"]
mod b5_catch_scope;
#[path = "features/b7_regexp.rs"]
mod b7_regexp;
#[path = "features/b9_date.rs"]
mod b9_date;
#[path = "features/b9_dataview.rs"]
mod b9_dataview;
#[path = "features/b9_assignment_reference.rs"]
mod b9_assignment_reference;
#[path = "features/b9_global_functions.rs"]
mod b9_global_functions;
#[path = "features/b9_iterator_prototypes.rs"]
mod b9_iterator_prototypes;
#[path = "features/b9_string_protocol.rs"]
mod b9_string_protocol;
#[path = "features/b9_string_concat.rs"]
mod b9_string_concat;
#[path = "features/b9_typedarray.rs"]
mod b9_typedarray;
#[path = "features/b9_typedarray_define.rs"]
mod b9_typedarray_define;
#[path = "features/b9_typedarray_from.rs"]
mod b9_typedarray_from;
#[path = "features/b9_numeric_index.rs"]
mod b9_numeric_index;
#[path = "features/arrow_functions.rs"]
mod arrow_functions;
#[path = "features/arrow_functions_return.rs"]
mod arrow_functions_return;
#[path = "features/builtins.rs"]
mod builtins_tests;
#[path = "features/class_super.rs"]
mod class_super;
#[path = "features/closures.rs"]
mod closures;
#[path = "features/complex.rs"]
mod complex;
#[path = "features/const_var_test.rs"]
mod const_var_test;
#[path = "features/control_flow.rs"]
mod control_flow;
#[path = "features/coercion_errors.rs"]
mod coercion_errors;
#[path = "features/dataview.rs"]
mod dataview;
#[path = "features/destructuring.rs"]
mod destructuring;
#[path = "features/debug_instanceof.rs"]
mod debug_instanceof;
#[path = "features/debug_instanceof2.rs"]
mod debug_instanceof2;
#[path = "features/debug_propset.rs"]
mod debug_propset;
#[path = "features/es6_syntax.rs"]
mod es6_syntax;
#[path = "features/error_builtins.rs"]
mod error_builtins;
#[path = "features/exception_unwinding.rs"]
mod exception_unwinding;
#[path = "features/functions.rs"]
mod functions;
#[path = "features/generators.rs"]
mod generators;
#[path = "features/json.rs"]
mod json;
#[path = "features/language_semantics.rs"]
mod language_semantics;
#[path = "features/logical_typeof.rs"]
mod logical_typeof;
#[path = "features/map.rs"]
mod map;
#[path = "features/new_target.rs"]
mod new_target;
#[path = "features/object_builtins.rs"]
mod object_builtins;
#[path = "features/objects_and_arrays.rs"]
mod objects_and_arrays;
#[path = "features/proxy.rs"]
mod proxy;
#[path = "features/reflect.rs"]
mod reflect;
#[path = "features/set.rs"]
mod set;
#[path = "features/stack_overflow.rs"]
mod stack_overflow;
#[path = "features/tagged_templates.rs"]
mod tagged_templates;
#[path = "features/string_utf16.rs"]
mod string_utf16;
#[path = "features/string_es6.rs"]
mod string_es6;
#[path = "features/symbol_test.rs"]
mod symbol_test;
#[path = "features/variables.rs"]
mod variables;
#[path = "features/weak_collections.rs"]
mod weak_collections;
#[path = "features/well_known_symbols.rs"]
mod well_known_symbols;
#[path = "features/typedarray_methods.rs"]
mod typedarray_methods;
#[path = "features/known_bugs.rs"]
mod known_bugs;
#[path = "features/architecture_regressions.rs"]
mod architecture_regressions;
#[path = "features/strict_mode.rs"]
mod strict_mode;
