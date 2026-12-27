//! Sorting with one copy of the sorting code.
//!
//! `slice::sort_by` is compiled again for each type and each closure, about
//! 6 KiB a time. These sort the places of the items instead, always with the
//! same code, and then move the items: for lists that are short, or not
//! sorted often.

use std::cmp::Ordering;

/// Stable sorting, as the methods of `slice` without `lean_`.
pub trait LeanSort<T> {
    fn lean_sort(&mut self)
    where
        T: Ord;
    fn lean_sort_by(&mut self, cmp: impl FnMut(&T, &T) -> Ordering);
    fn lean_sort_by_key<K: Ord>(&mut self, key: impl FnMut(&T) -> K);
}

impl<T> LeanSort<T> for [T] {
    fn lean_sort(&mut self)
    where
        T: Ord,
    {
        self.lean_sort_by(T::cmp);
    }

    fn lean_sort_by_key<K: Ord>(&mut self, mut key: impl FnMut(&T) -> K) {
        self.lean_sort_by(|a, b| key(a).cmp(&key(b)));
    }

    fn lean_sort_by(&mut self, mut cmp: impl FnMut(&T, &T) -> Ordering) {
        // most lists are sorted already
        if self.is_sorted_by(|a, b| cmp(a, b).is_le()) {
            return;
        }
        let mut to = places(self.len(), &mut |a, b| cmp(&self[a], &self[b]));
        for i in 0..to.len() {
            while to[i] != i {
                let j = to[i];
                self.swap(i, j);
                to.swap(i, j);
            }
        }
    }
}

/// The place of each of `n` items once they are sorted.
#[inline(never)]
fn places(n: usize, cmp: &mut dyn FnMut(usize, usize) -> Ordering) -> Vec<usize> {
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| cmp(a, b));
    let mut to = vec![0; n];
    for (place, &i) in order.iter().enumerate() {
        to[i] = place;
    }
    to
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_like_the_standard_library() {
        let mut x = 7u32;
        for n in 0..200 {
            let list: Vec<(u32, String)> = (0..n)
                .map(|i| {
                    x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    ((x >> 16) % 20, i.to_string())
                })
                .collect();
            let (mut a, mut b) = (list.clone(), list.clone());
            a.sort_by_key(|t| t.0);
            b.lean_sort_by_key(|t| t.0);
            assert_eq!(a, b);
            a.sort_by(|a, b| b.1.cmp(&a.1));
            b.lean_sort_by(|a, b| b.1.cmp(&a.1));
            assert_eq!(a, b);
            a.sort();
            b.lean_sort();
            assert_eq!(a, b);
        }
    }
}
