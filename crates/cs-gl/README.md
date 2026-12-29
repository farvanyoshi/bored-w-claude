# cs-gl

WebGL 1 and 2 in software, for the native engine. Used by
`cs-native` (`js/canvas/webgl.rs`).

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
| textures and buffers | the page's budget (256 MiB with its canvases), 4,096 a side | `gl.rs` `Budget`, `MAX_SIDE` |
| time | a deadline, looked at in loops | `exec.rs` `Stop` |

## Still to do

- Transform feedback, a stencil in a texture, uniforms inside blocks in
  `getActiveUniforms`, uploads from and reads into pixel buffers, and more of
  the errors the standard asks for.
- The Khronos conformance tests have not been run.
