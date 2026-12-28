# cs-gl

WebGL 1 and 2 in software, for the native engine. **In progress: it draws in
its own tests, but nothing uses the crate yet, so pages have no WebGL.**

No graphics card: pages run in a locked process, and shaders and buffers
come from strangers. No `unsafe` and no dependencies.

| file | what it does |
|---|---|
| `src/glsl/lex.rs` | the preprocessor and tokens of GLSL ES 1.00 and 3.00 |
| `src/glsl/parse.rs`, `types.rs` | the syntax tree, the types |
| `src/glsl/compile.rs` | tree to values: functions written out where they are called, loops with known turns unrolled, `if`s turned into selections |
| `src/glsl/functions.rs` | operators, constructors, built-in functions |
| `src/glsl/ir.rs` | the values: folding, sharing, what runs once a drawing, dead code, registers |
| `src/exec.rs` | the interpreter: 64 vertices or pixels an instruction, and branchless mathematics |
| `src/texture.rs` | formats, uploads, filters, mipmaps; 2D, cube, 3D and array textures |
| `src/link.rs` | two shaders to a program: attributes, varyings, uniforms, blocks |
| `src/raster.rs` | vertices to pixels: clipping, exact edges, depth, stencil, blending, threads by bands of rows |
| `src/gl.rs` | the state and the methods of a context, by number |

## Limits

| What | Limit | Where |
|---|---|---|
| tokens after macros | 524,288 | `lex.rs` `MAX_TOKENS` |
| nesting | 128 | `parse.rs` `MAX_DEPTH` |
| values, expressions written out | 400,000 and 1,000,000 | `ir.rs`, `compile.rs` |
| registers | 8,192 (256 bytes each) | `ir.rs` `MAX_REGS` |
| time | a deadline, looked at in loops | `exec.rs` `Stop` |

## Still to do

1. In `gl.rs`: transform feedback, queries, sync objects, integer vertex
   attributes given one by one, sharing a stencil with a texture, the many
   errors the standard asks for, and **one memory limit for all objects of
   a context** (there is only one for each object).
2. In cs-native: `getContext`, the interfaces, canvas and image uploads,
   extensions, showing the result.
3. A `cs-fuzz` target for shaders and one for calls; the Khronos
   conformance tests; pictures and frame rates compared with Chromium.
4. The size of the program with all of it.
