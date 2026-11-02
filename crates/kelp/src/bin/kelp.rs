//! `kelp`: run JavaScript files, evaluate snippets, or start a REPL.
//!
//! ```text
//! kelp FILE.js [ARGS…]       run a script (then its promise jobs)
//! kelp -e CODE               evaluate CODE and print the result
//! kelp --module FILE         run FILE as an ES module (also any `.mjs`)
//! kelp                       interactive REPL
//! kelp --dump-ast FILE       print the syntax tree
//! kelp --dump-bytecode FILE  print the compiled bytecode
//! ```

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

use kelp::Vm;

fn usage() -> ExitCode {
    eprintln!("usage: kelp [FILE.js [ARGS…] | -e CODE | --dump-ast FILE | --dump-bytecode FILE | --version]");
    ExitCode::from(2)
}

fn read(path: &str) -> Result<String, ExitCode> {
    std::fs::read_to_string(path).map_err(|e| {
        eprintln!("kelp: {path}: {e}");
        ExitCode::from(2)
    })
}

/// Report unhandled promise rejections left after the jobs ran.
fn report_unhandled(vm: &mut Vm) -> bool {
    let list = std::mem::take(&mut vm.unhandled);
    let mut any = false;
    for p in list {
        let reason = match &vm.heap.get(p).kind {
            kelp::Kind::Promise(d) if !d.handled => Some(d.value.clone()),
            _ => None,
        };
        if let Some(r) = reason {
            let t = vm.error_text(&r);
            eprintln!("Uncaught (in promise) {t}");
            any = true;
        }
    }
    any
}

/// A VM, collecting garbage every N allocations when KELP_GC_STRESS=N.
fn new_vm() -> Vm {
    let mut vm = Vm::new();
    if let Some(n) = std::env::var("KELP_GC_STRESS")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        vm.heap.set_stress(n);
    }
    vm
}

fn run_file(path: &str, args: &[String]) -> ExitCode {
    let src = match read(path) {
        Ok(s) => s,
        Err(c) => return c,
    };
    let mut vm = new_vm();
    let argv: Vec<kelp::Value> = args.iter().map(|a| kelp::Value::str(a)).collect();
    let arr = vm.new_array(argv);
    let g = vm.global;
    vm.hidden(g, "scriptArgs", kelp::Value::Obj(arr));
    vm.host.load_module = Some(kelp::module::file_loader());
    let module = path.ends_with(".mjs") || std::env::var_os("KELP_MODULE").is_some();
    let r = if module {
        vm.run_module_file(path)
    } else {
        vm.eval_script(&src, path, false)
    };
    let mut failed = false;
    if let Err(e) = r {
        let t = vm.error_text(&e);
        eprintln!("Uncaught {t}");
        failed = true;
    }
    vm.run_jobs();
    if report_unhandled(&mut vm) {
        failed = true;
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn eval_print(vm: &mut Vm, src: &str, file: &str) -> bool {
    let r = vm.eval_script(src, file, true);
    let ok = match r {
        Ok(v) => {
            let s = vm.inspect(&v, 0);
            println!("{s}");
            true
        }
        Err(e) => {
            let t = vm.error_text(&e);
            eprintln!("Uncaught {t}");
            false
        }
    };
    vm.run_jobs();
    report_unhandled(vm);
    ok
}

fn repl() -> ExitCode {
    let mut vm = new_vm();
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    if interactive {
        println!(
            "kelp {} — a JavaScript engine from scratch. Ctrl-D to exit.",
            env!("CARGO_PKG_VERSION")
        );
    }
    let mut buf = String::new();
    let mut lines = stdin.lock().lines();
    loop {
        if interactive {
            print!("{}", if buf.is_empty() { "> " } else { "… " });
            let _ = std::io::stdout().flush();
        }
        let Some(Ok(line)) = lines.next() else { break };
        buf.push_str(&line);
        buf.push('\n');
        // keep reading while the input is incomplete
        if let Err(e) = kelp::parser::parse(&buf) {
            if e.msg.contains("end of input") || e.msg.contains("Unterminated template") {
                continue;
            }
        }
        let src = std::mem::take(&mut buf);
        if src.trim().is_empty() {
            continue;
        }
        eval_print(&mut vm, &src, "repl");
    }
    if interactive {
        println!();
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    // the main thread has an 8 MiB stack; keep a margin for the CLI
    kelp::stack::set_limit(6 << 20);
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        None => repl(),
        Some("--version" | "-v") => {
            println!("kelp {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("--help" | "-h") => {
            usage();
            ExitCode::SUCCESS
        }
        Some("-e") => {
            let Some(code) = args.get(1) else {
                return usage();
            };
            let mut vm = new_vm();
            if eval_print(&mut vm, code, "eval") {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Some("--dump-ast") => {
            let Some(path) = args.get(1) else {
                return usage();
            };
            let src = match read(path) {
                Ok(s) => s,
                Err(c) => return c,
            };
            match kelp::parser::parse(&src) {
                Ok(p) => {
                    println!("{:#?}", p.body);
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{path}:{}:{}: SyntaxError: {}", e.line, e.col, e.msg);
                    ExitCode::from(1)
                }
            }
        }
        Some("--dump-bytecode") => {
            let Some(path) = args.get(1) else {
                return usage();
            };
            let src = match read(path) {
                Ok(s) => s,
                Err(c) => return c,
            };
            let prog = match kelp::parser::parse(&src) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("{path}:{}:{}: SyntaxError: {}", e.line, e.col, e.msg);
                    return ExitCode::from(1);
                }
            };
            match kelp::compiler::compile_program(&prog, path, false) {
                Ok(code) => {
                    dump(&code);
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{path}:{}: SyntaxError: {}", e.line, e.msg);
                    ExitCode::from(1)
                }
            }
        }
        Some("--module" | "-m") => {
            let Some(path) = args.get(1) else {
                return usage();
            };
            std::env::set_var("KELP_MODULE", "1");
            run_file(path, &args[2..])
        }
        Some(f) if f.starts_with('-') => usage(),
        Some(path) => run_file(path, &args[1..]),
    }
}

fn dump(code: &kelp::bytecode::Code) {
    print!("{}", code.disassemble());
    for f in &code.funcs {
        println!();
        dump(f);
    }
}
