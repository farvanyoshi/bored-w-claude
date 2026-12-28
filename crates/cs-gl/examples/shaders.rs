//! Compile the `.vert` and `.frag` files of a directory; how large their
//! programs are and how long 64 pixels take (without textures).
//!
//!     cargo run --release -p cs-gl --example shaders -- DIR

use std::time::{Duration, Instant};

use cs_gl::exec::{run, Env, Regs, Stop};
use cs_gl::glsl::compile::{compile, Stage};

fn main() {
    let dir = std::env::args().nth(1).expect("a directory");
    let files = std::fs::read_dir(dir).expect("read it");
    let mut files: Vec<_> = files.map(|f| f.expect("a file").path()).collect();
    files.sort();
    for f in files {
        let vertex = f.extension().is_some_and(|e| e == "vert");
        let stage = if vertex {
            Stage::Vertex
        } else {
            Stage::Fragment
        };
        let src = std::fs::read_to_string(&f).expect("read it");
        let name = f.file_name().unwrap_or_default().to_string_lossy();
        let start = Instant::now();
        let made = compile(stage, &src, &[]).and_then(|s| {
            let ins: Vec<u32> = s.inputs.iter().flat_map(|i| i.values.clone()).collect();
            let mut outs = s.position.clone();
            outs.extend(s.outputs.iter().flat_map(|o| o.values.clone()));
            outs.extend(s.kept);
            Ok(s.ir.finish(&ins, &outs)?.0)
        });
        let took = start.elapsed();
        match made {
            Err(e) => println!("{name}: {e}"),
            Ok(code) => {
                let mut r = Regs::default();
                r.fit(code.regs);
                let stop = Stop {
                    deadline: Some(Instant::now() + Duration::from_secs(1)),
                    ..Stop::default()
                };
                let env = Env {
                    uniforms: &[1.0f32.to_bits(); 4096],
                    textures: &[],
                    stop: &stop,
                };
                run(&code.before, &[], &mut r, &env);
                let start = Instant::now();
                let done = (0..1000).all(|_| run(&code.main, &code.tex, &mut r, &env));
                if !done {
                    println!("{name}: compiled in {took:.1?}, stopped after a second");
                    continue;
                }
                println!(
                    "{name}: {} + {} steps, {} registers, {} textures, compiled in {took:.1?}, {:.0} ns a pixel",
                    code.before.len(),
                    code.main.len(),
                    code.regs,
                    code.tex.len(),
                    start.elapsed().as_nanos() as f64 / 64_000.0
                );
            }
        }
    }
}
