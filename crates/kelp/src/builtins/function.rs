//! Function constructor and Function.prototype.

use std::rc::Rc;

use crate::ast::{Expr, Program, Stmt};
use crate::object::*;
use crate::value::*;
use crate::vm::{Call, ErrKind, JsResult, Vm};

fn function_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let proto = vm.realm.function_proto;
    dynamic_function(vm, c, "function", proto)
}

/// Is `src` a single parenthesized function and nothing else? (The
/// parameters and the body are each checked alone, so that neither can
/// close the other's brackets or comments.)
fn parse_dynamic(vm: &mut Vm, src: &str) -> Result<Program, Value> {
    let mut prog = match crate::parser::parse(src) {
        Ok(p) => p,
        Err(e) => {
            return vm.throw(
                ErrKind::Syntax,
                format!("{} (Function:{}:{})", e.msg, e.line, e.col),
            )
        }
    };
    let end = src.chars().count() - 1;
    if let [Stmt::Expr(Expr::Paren(x), _)] = &mut prog.body[..] {
        if let Expr::Function(f) = &mut **x {
            if let Some(f) = Rc::get_mut(f).filter(|f| f.span == (1, end)) {
                // `anonymous` is only the name, not a binding
                f.named_expr = false;
                return Ok(prog);
            }
        }
    }
    vm.throw(ErrKind::Syntax, "Invalid function source")
}

/// CreateDynamicFunction: `Function`, `GeneratorFunction`,
/// `AsyncFunction` and `AsyncGeneratorFunction`.
pub fn dynamic_function(vm: &mut Vm, c: &Call, keyword: &str, fallback: ObjRef) -> JsResult {
    vm.may_eval()?;
    let n = c.args.len();
    let mut params = Vec::new();
    for a in c.args.iter().take(n.saturating_sub(1)) {
        params.push(vm.to_string(a)?.to_rust());
    }
    let params = params.join(",");
    let body = if n > 0 {
        vm.to_string(&c.args[n - 1])?.to_rust()
    } else {
        String::new()
    };
    let src = |p: &str, b: &str| format!("({keyword} anonymous({p}\n) {{\n{b}\n}})");
    parse_dynamic(vm, &src(&params, ""))?;
    parse_dynamic(vm, &src("", &body))?;
    let prog = parse_dynamic(vm, &src(&params, &body))?;
    let code = match crate::compiler::compile_program(&prog, "Function", true) {
        Ok(code) => code,
        Err(e) => return vm.throw(ErrKind::Syntax, format!("{} (Function:{})", e.msg, e.line)),
    };
    let f = vm.run_code(code)?;
    if let (Some(nt), Value::Obj(o)) = (c.new_target, &f) {
        let o = *o;
        let proto = vm.proto_from_ctor(nt, fallback)?;
        vm.heap.get_mut(o).proto = Some(proto);
    }
    Ok(f)
}

fn this_callable(vm: &mut Vm, c: &Call, what: &str) -> Result<(), Value> {
    if !vm.is_callable(&c.this) {
        let d = vm.describe(&c.this);
        return vm.type_error(format!(
            "Function.prototype.{what} called on {d}, which is not a function"
        ));
    }
    Ok(())
}

fn call(vm: &mut Vm, c: &Call) -> JsResult {
    this_callable(vm, c, "call")?;
    let this = c.arg(0);
    let args = if c.args.len() > 1 { &c.args[1..] } else { &[] };
    vm.call(&c.this, this, args)
}

/// CreateListFromArrayLike.
pub fn list_from_array_like(vm: &mut Vm, v: &Value) -> Result<Vec<Value>, Value> {
    match v {
        Value::Undefined | Value::Null => Ok(Vec::new()),
        Value::Obj(o) => {
            if let Kind::Array(el) = &vm.heap.get(*o).kind {
                if !el.iter().any(|x| matches!(x, Value::Empty)) {
                    return Ok(el.clone());
                }
            }
            let n = vm.length_of(v)?;
            let mut out = Vec::with_capacity(n.min(1 << 16));
            for i in 0..n {
                vm.tick()?;
                out.push(vm.get_elem(v, &Value::Num(i as f64))?);
            }
            Ok(out)
        }
        _ => vm.type_error("CreateListFromArrayLike called on non-object"),
    }
}

fn apply(vm: &mut Vm, c: &Call) -> JsResult {
    this_callable(vm, c, "apply")?;
    let args = list_from_array_like(vm, &c.arg(1))?;
    vm.call(&c.this, c.arg(0), &args)
}

fn bind(vm: &mut Vm, c: &Call) -> JsResult {
    this_callable(vm, c, "bind")?;
    let target = c.this.as_obj().unwrap();
    let bound_args: Vec<Value> = c.args.iter().skip(1).cloned().collect();
    let proto = vm.get_prototype_of(target)?;
    let nk = vm.names.name.clone();
    let lk = vm.names.length.clone();
    let tname = match vm.get_prop(target, &nk, &c.this)? {
        Value::Str(s) => s.to_rust(),
        _ => String::new(),
    };
    // only an own `length` counts, truncated to an integer
    let tlen = match vm.get_own_checked(target, &lk)? {
        Some(_) => match vm.get_prop(target, &lk, &c.this)? {
            Value::Num(n) if !n.is_nan() => n.trunc(),
            _ => 0.0,
        },
        None => 0.0,
    };
    let len = (tlen - bound_args.len() as f64).max(0.0);
    let o = vm.alloc(Object::new(
        proto,
        Kind::Bound(Box::new(Bound {
            target,
            this: c.arg(0),
            args: bound_args,
        })),
    ));
    let ob = vm.heap.get_mut(o);
    ob.props
        .insert(lk, Prop::data(Value::Num(len), CONFIGURABLE));
    ob.props.insert(
        nk,
        Prop::data(Value::str(&format!("bound {tname}")), CONFIGURABLE),
    );
    Ok(Value::Obj(o))
}

fn to_string(vm: &mut Vm, c: &Call) -> JsResult {
    let Value::Obj(o) = &c.this else {
        return vm.type_error("Function.prototype.toString requires that 'this' be a Function");
    };
    let s = match &vm.heap.get(*o).kind {
        Kind::Closure(cl) => match &cl.code.source {
            Some((src, a, b)) if &*cl.code.file != crate::prelude::FILE => {
                src.chars().skip(*a).take(b - a).collect::<String>()
            }
            _ => format!("function {}() {{ [native code] }}", cl.code.name),
        },
        Kind::Native(_) | Kind::Bound(_) => {
            let nk = vm.names.name.clone();
            let n = match vm.get_prop(*o, &nk, &c.this)? {
                Value::Str(s) => s.to_rust(),
                _ => String::new(),
            };
            // `get $&` is not a NativeFunction's name: show the accessor alone.
            let n = match n.split_once(' ') {
                Some((kw @ ("get" | "set"), rest))
                    if !rest
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '$') =>
                {
                    kw.to_string()
                }
                _ => n,
            };
            format!("function {n}() {{ [native code] }}")
        }
        Kind::Proxy(p) if p.callable => "function () { [native code] }".to_string(),
        _ => {
            return vm.type_error("Function.prototype.toString requires that 'this' be a Function")
        }
    };
    Ok(Value::str(&s))
}

fn has_instance(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(vm.ordinary_has_instance(&c.this, &c.arg(0))?))
}

fn throw_type_error(vm: &mut Vm, _c: &Call) -> JsResult {
    vm.type_error("'caller', 'callee', and 'arguments' properties may not be accessed on strict mode functions")
}

pub fn install(vm: &mut Vm) {
    let fp = vm.realm.function_proto;
    {
        let (lk, nk) = (vm.names.length.clone(), vm.names.name.clone());
        let f = vm.heap.get_mut(fp);
        f.props
            .insert(lk, Prop::data(Value::Num(0.0), CONFIGURABLE));
        f.props.insert(nk, Prop::data(Value::str(""), CONFIGURABLE));
    }
    let ctor = vm.make_ctor("Function", 1, function_ctor, fp);
    vm.realm.function_ctor = ctor;
    vm.realm.fn_call = vm.method(fp, "call", 1, call);
    vm.realm.fn_apply = vm.method(fp, "apply", 2, apply);
    vm.method(fp, "bind", 1, bind);
    vm.method(fp, "toString", 0, to_string);
    let hi = vm.sym.has_instance.clone();
    let m = vm.method_sym(fp, hi.clone(), "[Symbol.hasInstance]", 1, has_instance);
    if let Some(p) = vm.heap.get_mut(fp).props.get_mut(&PropKey::Sym(hi)) {
        p.flags = 0;
    }
    let _ = m;
    // %ThrowTypeError% (§10.2.4.1): one shared, frozen function.
    let tte = vm.native("", 0, throw_type_error);
    {
        let o = vm.heap.get_mut(tte);
        let keys: Vec<PropKey> = (0..o.props.len())
            .filter_map(|i| o.props.key_at(i).cloned())
            .collect();
        for k in keys {
            if let Some(p) = o.props.get_mut(&k) {
                p.flags = 0;
            }
        }
        o.extensible = false;
    }
    vm.realm.throw_type_error = tte;
    // §20.2.4: poisoned `caller` / `arguments` on Function.prototype.
    for name in ["caller", "arguments"] {
        vm.heap.get_mut(fp).props.insert(
            PropKey::Str(JsStr::new(name)),
            Prop {
                slot: Slot::Accessor(Some(tte), Some(tte)),
                flags: CONFIGURABLE,
            },
        );
    }
    let g = vm.global;
    vm.hidden(g, "Function", Value::Obj(ctor));
}
