//! Hint labels for keyboard link following (Vimium style).

const ALPHABET: &[char] = &[
    'a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l', 'q', 'w', 'e', 'r', 't', 'y', 'u', 'i', 'o', 'p',
];

/// `n` distinct prefix-free labels, all of equal length, using the home row first.
pub fn labels(n: usize) -> Vec<String> {
    if n == 0 {
        return Vec::new();
    }
    let base = ALPHABET.len();
    let mut len = 1;
    while base.pow(len as u32) < n {
        len += 1;
    }
    (0..n)
        .map(|mut i| {
            let mut s = Vec::with_capacity(len);
            for _ in 0..len {
                s.push(ALPHABET[i % base]);
                i /= base;
            }
            s.into_iter().collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn unique_and_prefix_free() {
        for n in [1, 5, 19, 20, 400] {
            let l = super::labels(n);
            assert_eq!(l.len(), n);
            let set: std::collections::HashSet<_> = l.iter().collect();
            assert_eq!(set.len(), n);
            let len = l[0].len();
            assert!(l.iter().all(|s| s.len() == len));
        }
    }
}
