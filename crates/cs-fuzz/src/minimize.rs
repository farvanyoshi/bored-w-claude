//! Making a failing input small: remove lines, then shrinking runs of
//! bytes, keeping each removal that still fails the same way.

/// Shrink `input` while `fails` holds. `budget` caps the number of tries.
pub fn minimize(input: &[u8], budget: usize, fails: &mut dyn FnMut(&[u8]) -> bool) -> Vec<u8> {
    let mut best = input.to_vec();
    let mut tries = 0;
    // lines first: text inputs shrink fastest that way
    let mut changed = true;
    while changed && tries < budget {
        changed = false;
        let lines: Vec<&[u8]> = best.split_inclusive(|&b| b == b'\n').collect();
        if lines.len() < 2 {
            break;
        }
        let mut chunk = lines.len() / 2;
        while chunk >= 1 && tries < budget {
            let mut i = 0;
            let mut cur: Vec<Vec<u8>> = best
                .split_inclusive(|&b| b == b'\n')
                .map(|l| l.to_vec())
                .collect();
            while i < cur.len() && tries < budget {
                let end = (i + chunk).min(cur.len());
                let cand: Vec<u8> = cur[..i]
                    .iter()
                    .chain(cur[end..].iter())
                    .flatten()
                    .copied()
                    .collect();
                tries += 1;
                if cand.len() < best.len() && fails(&cand) {
                    best = cand;
                    cur.drain(i..end);
                    changed = true;
                } else {
                    i += chunk;
                }
            }
            chunk /= 2;
        }
    }
    // then runs of bytes, halving the run length
    let mut chunk = (best.len() / 2).max(1);
    while chunk >= 1 && tries < budget {
        let mut i = 0;
        while i < best.len() && tries < budget {
            let end = (i + chunk).min(best.len());
            let mut cand = best[..i].to_vec();
            cand.extend_from_slice(&best[end..]);
            tries += 1;
            if fails(&cand) {
                best = cand;
            } else {
                i += chunk;
            }
        }
        if chunk == 1 {
            break;
        }
        chunk /= 2;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_part_that_matters() {
        let input = b"line one\nline two has BUG in it\nline three\nmore\n".to_vec();
        let mut calls = 0;
        let out = minimize(&input, 10_000, &mut |d| {
            calls += 1;
            d.windows(3).any(|w| w == b"BUG")
        });
        assert_eq!(out, b"BUG");
        assert!(calls < 400, "{calls} calls");
        // the budget stops it early, with something that still fails
        let out = minimize(&input, 3, &mut |d| d.windows(3).any(|w| w == b"BUG"));
        assert!(out.windows(3).any(|w| w == b"BUG"));
    }
}
