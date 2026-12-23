//! Moving what the terminal already shows instead of sending it again.

/// How far the picture moved: row `r` now shows what row `r + by` showed.
/// `same(new, old, col)` compares a cell (or strip of cells) of the new
/// picture with one that is on the screen. None if moving saves sending fewer
/// than `least` of them.
pub fn find(
    rows: usize,
    cols: usize,
    least: i32,
    same: impl Fn(usize, usize, usize) -> bool,
) -> Option<i32> {
    let still: Vec<bool> = (0..rows * cols)
        .map(|i| same(i / cols, i / cols, i % cols))
        .collect();
    // most frames change little or nothing: don't look for a move there
    if rows < 3 || (still.iter().filter(|s| !**s).count() as i32) < least {
        return None;
    }
    let n = rows as i32;
    // cells a move by `by` saves, minus those it spoils
    let gain = |by: i32| -> i32 {
        let mut gain = 0;
        for r in 0..n {
            let old = r + by;
            for c in 0..cols {
                let still = still[r as usize * cols + c];
                let moved = (0..n).contains(&old) && same(r as usize, old as usize, c);
                gain += moved as i32 - still as i32;
            }
        }
        gain
    };
    (1..n - 1)
        .flat_map(|d| [d, -d])
        .map(|by| (gain(by), by))
        // the shortest of equally good moves
        .max_by_key(|&(g, by)| (g, -by.abs()))
        .filter(|&(g, _)| g >= least)
        .map(|(_, by)| by)
}

/// Move the text (and the images in it) in rows `top..top + rows` up by
/// `by`, or down if it is negative. The rows this frees become blank.
pub fn lines(top: u32, rows: u32, by: i32, out: &mut Vec<u8>) {
    let (first, last) = (top + 1, top + rows);
    let n = by.unsigned_abs();
    let how = if by > 0 { 'M' } else { 'L' };
    out.extend_from_slice(
        format!("\x1b[0m\x1b[{first};{last}r\x1b[{first};1H\x1b[{n}{how}\x1b[r").as_bytes(),
    );
}

/// Move the rows of a grid like [`lines`] does; the freed ones get `blank`.
pub fn grid<T: Clone>(grid: &mut [T], cols: usize, by: i32, blank: T) {
    let n = (by.unsigned_abs() as usize * cols).min(grid.len());
    if by > 0 {
        grid.rotate_left(n);
        let at = grid.len() - n;
        grid[at..].fill(blank);
    } else {
        grid.rotate_right(n);
        grid[..n].fill(blank);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(old: &str, new: &str) -> Option<i32> {
        let (o, n) = (old.as_bytes(), new.as_bytes());
        find(o.len(), 1, 2, |a, b, _| n[a] == o[b])
    }

    #[test]
    fn moves_are_found() {
        assert_eq!(found("abcdefgh", "cdefghij"), Some(2));
        assert_eq!(found("abcdefgh", "xyzabcde"), Some(-3));
        assert_eq!(found("abcdefgh", "abcdefgh"), None);
        assert_eq!(found("abcdefgh", "abcdefgx"), None, "one row changed");
        assert_eq!(found("abcdefgh", "ijklmnop"), None, "another page");
        assert_eq!(found("Habcdefg", "Hcdefghi"), Some(2), "below a header");
        assert_eq!(found("a       ", "        "), None);
    }

    #[test]
    fn grids_move() {
        let mut g = [1, 2, 3, 4, 5, 6];
        grid(&mut g, 2, 1, 0);
        assert_eq!(g, [3, 4, 5, 6, 0, 0]);
        grid(&mut g, 2, -2, 9);
        assert_eq!(g, [9, 9, 9, 9, 3, 4]);
    }
}
