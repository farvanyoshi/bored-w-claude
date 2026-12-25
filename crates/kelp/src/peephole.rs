//! Shorter bytecode: a statement such as `x = y;` or `i++;` leaves a value
//! that the next instruction drops, and `a.b` needs no copy of `a`.

use crate::bytecode::Op;

/// Take out of `ops` what has no effect, and keep the jumps and the
/// `(pc, line)` table right.
pub fn shorten(ops: Vec<Op>, lines: &mut [(u32, u32)]) -> Vec<Op> {
    let mut target = vec![false; ops.len() + 1];
    for op in &ops {
        if let Some(t) = op.target() {
            target[t as usize] = true;
        }
    }
    let mut out: Vec<Op> = Vec::with_capacity(ops.len());
    // the new place of each instruction
    let mut to = Vec::with_capacity(ops.len() + 1);
    let mut i = 0;
    while i < ops.len() {
        let (n, short): (usize, &[Op]) = match ops[i..] {
            [Op::GetLocal(a), Op::ToNumeric, Op::Dup, Op::Inc, Op::SetLocal(b), Op::Pop, ..]
                if a == b =>
            {
                (6, &[Op::IncLocal(a)])
            }
            [Op::Dup, step @ (Op::Inc | Op::Dec), set, Op::Pop, ..] if stores(set) => {
                (4, &[step, set])
            }
            [Op::Dup, set, Op::Pop, ..] if stores(set) => (3, &[set]),
            [Op::GetLocal(a), Op::GetProp(c), ..] => (2, &[Op::LocalProp(a, c)]),
            _ => (1, &ops[i..=i]),
        };
        // nothing may jump into the middle
        let whole = !target[i + 1..i + n].contains(&true);
        let (n, short) = if whole { (n, short) } else { (1, &ops[i..=i]) };
        to.extend(std::iter::repeat_n(out.len() as u32, n));
        out.extend_from_slice(short);
        i += n;
    }
    to.push(out.len() as u32);
    for op in &mut out {
        if let Some(t) = op.target() {
            *op = op.with_target(to[t as usize]);
        }
    }
    for (pc, _) in lines {
        *pc = to[*pc as usize];
    }
    out
}

/// Does `op` only store the value on top of the stack, and drop it?
fn stores(op: Op) -> bool {
    matches!(
        op,
        Op::SetLocal(_) | Op::SetEnv(..) | Op::SetLocalChk(..) | Op::SetEnvChk(..)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_get_shorter_and_jumps_stay_right() {
        let ops = vec![
            Op::Undef,
            Op::Dup,
            Op::SetLocal(0),
            Op::Pop,
            Op::GetLocal(1), // 4
            Op::ToNumeric,
            Op::Dup,
            Op::Inc,
            Op::SetLocal(1),
            Op::Pop,
            Op::JumpIfTrue(4),
            Op::Dup,
            Op::SetLocal(0), // 12: jumped to
            Op::Pop,
            Op::Jump(12),
            Op::Jump(16),
        ];
        let mut lines = [(0, 1), (4, 2), (11, 3)];
        let short = shorten(ops, &mut lines);
        assert_eq!(
            short,
            [
                Op::Undef,
                Op::SetLocal(0),
                Op::IncLocal(1),
                Op::JumpIfTrue(2),
                Op::Dup,
                Op::SetLocal(0),
                Op::Pop,
                Op::Jump(5),
                Op::Jump(9),
            ]
        );
        assert_eq!(lines, [(0, 1), (2, 2), (4, 3)]);
    }

    #[test]
    fn a_property_of_a_local_is_one_step() {
        let ops = vec![
            Op::GetLocal(1),
            Op::GetProp(3),
            Op::GetLocal(2),
            Op::GetProp(4), // jumped to
            Op::Jump(3),
        ];
        assert_eq!(
            shorten(ops, &mut []),
            [
                Op::LocalProp(1, 3),
                Op::GetLocal(2),
                Op::GetProp(4),
                Op::Jump(2),
            ]
        );
    }
}
