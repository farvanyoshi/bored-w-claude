# cs-gl

WebGL 1 and 2 in software, for the native engine. **In progress: only the
shader compiler and interpreter exist, and nothing uses the crate yet.**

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
| `src/texture.rs` | what a texture call is; reading them is a stub |

## Limits

| What | Limit | Where |
|---|---|---|
| tokens after macros | 524,288 | `lex.rs` `MAX_TOKENS` |
| nesting | 128 | `parse.rs` `MAX_DEPTH` |
| values, expressions written out | 400,000 and 1,000,000 | `ir.rs`, `compile.rs` |
| registers | 8,192 (256 bytes each) | `ir.rs` `MAX_REGS` |
| time | a deadline, looked at in loops | `exec.rs` `Stop` |

## Still to do

1. `texture.rs`: formats, uploads, filters, mipmaps, cube, 3D and array
   textures; incomplete ones read as black.
2. The rasterizer: vertices in batches, clipping, exact edges from a
   division a row, groups of 2 by 2 pixels from several triangles in one
   batch, depth and stencil, blending, threads by bands of rows.
3. The WebGL state: objects, checks and errors, `getParameter`, uniform
   blocks, transform feedback, instancing.
4. In cs-native: `getContext`, the interfaces, canvas and image uploads,
   showing the result, a memory limit.
5. A `cs-fuzz` target for shaders and one for calls; the Khronos
   conformance tests; pictures compared with Chromium.
