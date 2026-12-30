//! One libFuzzer binary for every cs-fuzz target; `CS_FUZZ_TARGET` picks
//! which. The generators, oracles and limits are cs-fuzz's own.

#![no_main]

use std::sync::OnceLock;

use cs_fuzz::exec::{self, Outcome};
use cs_fuzz::targets::{by_name, Target};
use libfuzzer_sys::fuzz_target;

// so that the browser's memory budget works here too
#[global_allocator]
static ALLOC: cs_mem::Counting = cs_mem::Counting;

static TARGET: OnceLock<&Target> = OnceLock::new();

fuzz_target!(
    init: {
        // replaces libFuzzer's hook, which would abort on a panic the
        // browser raises on purpose (over the memory budget)
        exec::install_hook();
        cs_mem::set_limit(cs_mem::DEFAULT_LIMIT);
        kelp::stack::set_limit(6 << 20);
        let name = std::env::var("CS_FUZZ_TARGET").unwrap_or_default();
        let target = by_name(&name).unwrap_or_else(|| {
            eprintln!("set CS_FUZZ_TARGET to a name from `cs-fuzz list`, not {name:?}");
            std::process::exit(2)
        });
        let _ = TARGET.set(target);
    },
    |data: &[u8]| {
        let outcome = exec::run(TARGET.get().expect("set in init"), data);
        if outcome != Outcome::Ok {
            eprintln!("cs-fuzz finding: {}", outcome.describe());
            std::process::abort();
        }
    }
);
