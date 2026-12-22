//! ES modules: runs the module graph in `tests/modules/` through the file
//! loader and compares the console output line by line, normally and
//! under GC stress (every module record, namespace and pending import
//! promise must survive collections).

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

fn dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/modules")
}

fn vm_with_console(gc_stress: Option<usize>) -> (kelp::Vm, Rc<RefCell<String>>) {
    let mut vm = kelp::Vm::new();
    if let Some(n) = gc_stress {
        vm.heap.set_stress(n);
    }
    let out = Rc::new(RefCell::new(String::new()));
    let sink = out.clone();
    vm.host.console = Box::new(move |_level, text| {
        let mut o = sink.borrow_mut();
        o.push_str(text);
        o.push('\n');
    });
    vm.host.load_module = Some(kelp::module::file_loader());
    (vm, out)
}

const MAIN_EXPECTED: &str = "\
side effect runs first
{ K: <uninitialized>, a: <uninitialized>, c: <uninitialized>, default: <uninitialized>, fa: [Function: fa], v: undefined }
this undefined
default undefined pi 3.14
live 0
live 2 2
ns PI,count,default,inc [object Module] null false
ns write TypeError
import write TypeError
star A B A B a,b,both,string name
cycle a sees BV, b sees AV
tdz ReferenceError,ReferenceError,ReferenceError,ReferenceError,ReferenceError,function,23,function,23
tdz cycle read let ReferenceError|read const ReferenceError|read class ReferenceError|typeof ReferenceError|ns.a ReferenceError|ns.default ReferenceError|getOwnPropertyDescriptor ReferenceError|getOwnPropertyDescriptors ReferenceError|spread ReferenceError|assign ReferenceError|keys ReferenceError|hasOwnProperty ReferenceError|propertyIsEnumerable ReferenceError|defineProperty ReferenceError|Reflect.getOwnPropertyDescriptor ReferenceError|in ok|var ok|console.log ok|fa|after: 1,1,2,function,v,5|1,true,true,false|true|false|K,a,c,default,fa,v|{\"a\":1,\"c\":2,\"default\":5,\"v\":\"v\"}
json json-mod 3
meta true null
dynamic late /sub/late.mjs true
tla true
./missing.mjs TypeError
./bad-import.mjs SyntaxError
./ambiguous.mjs SyntaxError
./undeclared-export.mjs SyntaxError
./duplicate-export.mjs SyntaxError
cached error RangeError true
";

fn run_main(gc_stress: Option<usize>) {
    let (mut vm, out) = vm_with_console(gc_stress);
    let path = dir().join("main.mjs");
    if let Err(e) = vm.run_module_file(path.to_str().unwrap()) {
        panic!("main.mjs: {}\n{}", vm.error_text(&e), out.borrow());
    }
    assert_eq!(*out.borrow(), MAIN_EXPECTED);
}

#[test]
fn module_graph() {
    run_main(None);
}

#[test]
fn module_graph_gc_stress() {
    run_main(Some(97));
}

#[test]
fn dynamic_import_from_a_classic_script() {
    for stress in [None, Some(97)] {
        let (mut vm, out) = vm_with_console(stress);
        let path = dir().join("script.js");
        let src = std::fs::read_to_string(&path).unwrap();
        vm.eval_script(&src, path.to_str().unwrap(), false)
            .unwrap_or_else(|e| panic!("{}", vm.error_text(&e)));
        vm.run_jobs();
        assert_eq!(*out.borrow(), "script import late\n");
    }
}

#[test]
fn evaluation_error_rejects_the_entry() {
    let (mut vm, _out) = vm_with_console(None);
    let path = dir().join("throws.mjs");
    let e = vm.run_module_file(path.to_str().unwrap()).unwrap_err();
    assert!(
        vm.error_text(&e).contains("module body failed"),
        "{}",
        vm.error_text(&e)
    );
}

#[test]
fn early_errors_are_syntax_errors() {
    let (mut vm, _out) = vm_with_console(None);
    for src in [
        "export const x = 1; export { x };",
        "export { nothere };",
        "import { a } from './x.mjs'; let a;",
        "import { a as 'x' } from './x.mjs';",
        "export default 1; export default 2;",
        "if (true) { export const y = 1; }",
        "import.meta = 1;",
        "import { a } from './x.mjs' with { type: 'css' };",
    ] {
        let err = vm.module_compile(src, "file:///early.mjs").err();
        let err = err.unwrap_or_else(|| panic!("{src}: compiled"));
        assert!(
            vm.error_text(&err).starts_with("SyntaxError"),
            "{src}: {}",
            vm.error_text(&err)
        );
    }
    // import/export declarations and import.meta are module-only
    for src in ["import x from 'y';", "export const z = 1;", "import.meta"] {
        let r = vm.eval_script(src, "script.js", false);
        let e = r.err().unwrap_or_else(|| panic!("{src}: ran as a script"));
        assert!(vm.error_text(&e).starts_with("SyntaxError"), "{src}");
    }
    // but import() is an expression in scripts too
    assert!(vm
        .eval_script("typeof import('./nowhere.mjs').then", "s.js", true)
        .is_ok());
}

#[test]
fn without_a_loader_import_rejects() {
    let mut vm = kelp::Vm::new();
    let p = vm
        .eval_script("import('./a.mjs').catch(e => e.name)", "s.js", true)
        .unwrap();
    vm.run_jobs();
    let kelp::Value::Obj(p) = p else { panic!() };
    match vm.promise_result(p) {
        Some(Ok(kelp::Value::Str(s))) => assert_eq!(s.to_rust(), "TypeError"),
        other => panic!("{:?}", other.map(|r| r.map(|v| vm.display(&v)))),
    }
}

#[test]
fn using_at_the_top_level_of_a_module() {
    for stress in [None, Some(97)] {
        let (mut vm, out) = vm_with_console(stress);
        let path = dir().join("using.mjs");
        vm.run_module_file(path.to_str().unwrap())
            .unwrap_or_else(|e| panic!("{}", vm.error_text(&e)));
        assert_eq!(*out.borrow(), "body true null\ndispose b\ndispose a\n");
    }
    // modules only: scripts and eval code reject top-level declarations
    let (mut vm, _out) = vm_with_console(None);
    for src in ["using x = null;", "await using x = null;", "{ using x; }"] {
        let e = vm.eval_script(src, "s.js", false).err();
        let e = e.unwrap_or_else(|| panic!("{src}: ran as a script"));
        assert!(vm.error_text(&e).starts_with("SyntaxError"), "{src}");
    }
    assert!(vm
        .module_compile("using x = null;", "file:///u.mjs")
        .is_ok());
    assert!(vm.module_compile("using x;", "file:///u.mjs").is_err());
}

#[test]
fn top_level_await_blocks_only_importers() {
    for stress in [None, Some(97)] {
        let (mut vm, out) = vm_with_console(stress);
        let path = dir().join("sibling.mjs");
        vm.run_module_file(path.to_str().unwrap())
            .unwrap_or_else(|e| panic!("{}", vm.error_text(&e)));
        assert_eq!(*out.borrow(), "sync false\nmain true\n");
    }
}
