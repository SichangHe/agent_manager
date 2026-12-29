//! Fewer generic copies: collecting, extending and sorting go through `&mut dyn`,
//! so the heavy code is compiled once per item type, not once per iterator chain or closure.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    hash::Hash,
    iter::from_fn,
};

/// An iterator, erased to its `next` alone: a `dyn Iterator` would also compile `nth` and more for each chain.
pub type Next<'a, A> = &'a mut dyn FnMut() -> Option<A>;

/// What an iterator of `A` can be collected into.
pub trait Gather<A>: Sized {
    fn gather(items: Next<A>) -> Self;
}

impl<T> Gather<T> for Vec<T> {
    fn gather(items: Next<T>) -> Self {
        from_fn(items).collect()
    }
}

impl<T> Gather<T> for VecDeque<T> {
    fn gather(items: Next<T>) -> Self {
        from_fn(items).collect()
    }
}

// Inserting one by one also avoids the sort that `BTreeMap::from_iter` does.
impl<K: Ord, V> Gather<(K, V)> for BTreeMap<K, V> {
    fn gather(items: Next<(K, V)>) -> Self {
        let mut map = BTreeMap::new();
        for (key, value) in from_fn(items) {
            map.insert(key, value);
        }
        map
    }
}

impl<T: Ord> Gather<T> for BTreeSet<T> {
    fn gather(items: Next<T>) -> Self {
        let mut set = BTreeSet::new();
        for item in from_fn(items) {
            set.insert(item);
        }
        set
    }
}

impl<K: Eq + Hash, V> Gather<(K, V)> for HashMap<K, V> {
    fn gather(items: Next<(K, V)>) -> Self {
        from_fn(items).collect()
    }
}

impl<T: Eq + Hash> Gather<T> for HashSet<T> {
    fn gather(items: Next<T>) -> Self {
        from_fn(items).collect()
    }
}

impl<A> Gather<A> for String
where
    String: FromIterator<A>,
{
    fn gather(items: Next<A>) -> Self {
        from_fn(items).collect()
    }
}

impl Gather<(String, serde_json::Value)> for serde_json::Map<String, serde_json::Value> {
    fn gather(items: Next<(String, serde_json::Value)>) -> Self {
        from_fn(items).collect()
    }
}

impl<A> Gather<A> for serde_json::Value
where
    serde_json::Value: FromIterator<A>,
{
    fn gather(items: Next<A>) -> Self {
        from_fn(items).collect()
    }
}

/// Stops at the first `Err`, as collecting into a `Result` does.
impl<A, E, C: Gather<A>> Gather<Result<A, E>> for Result<C, E> {
    fn gather(items: Next<Result<A, E>>) -> Self {
        let mut error = None;
        let all = C::gather(&mut || match error {
            Some(_) => None,
            None => items()?.map_err(|e| error = Some(e)).ok(),
        });
        match error {
            Some(error) => Err(error),
            None => Ok(all),
        }
    }
}

/// Stops at the first `None`, as collecting into an `Option` does.
impl<A, C: Gather<A>> Gather<Option<A>> for Option<C> {
    fn gather(items: Next<Option<A>>) -> Self {
        let mut none = false;
        let all = C::gather(&mut || {
            if none {
                return None;
            }
            let item = items()?;
            none = item.is_none();
            item
        });
        (!none).then_some(all)
    }
}

fn extend_dyn<A, C: Extend<A>>(into: &mut C, items: Next<A>) {
    into.extend(from_fn(items));
}

pub trait GatherExt: Iterator + Sized {
    fn gather<C: Gather<Self::Item>>(mut self) -> C {
        C::gather(&mut || self.next())
    }
}

impl<I: Iterator> GatherExt for I {}

pub trait AddAll<A>: Extend<A> + Sized {
    fn add_all(&mut self, items: impl IntoIterator<Item = A>) {
        let mut items = items.into_iter();
        extend_dyn(self, &mut || items.next());
    }
}

impl<A, C: Extend<A>> AddAll<A> for C {}

/// The swaps that bring items `0..len` into the stable order of `compare`.
fn swaps(len: usize, compare: &mut dyn FnMut(usize, usize) -> Ordering) -> Vec<(usize, usize)> {
    let mut order: Vec<usize> = Vec::with_capacity(len);
    for i in 0..len {
        order.push(i);
    }
    order.sort_by(|&a, &b| compare(a, b));
    let mut placed = vec![false; len];
    let mut swaps = Vec::new();
    for start in 0..len {
        let mut i = start;
        while !placed[i] {
            placed[i] = true;
            let from = order[i];
            if from != start {
                swaps.push((i, from));
                i = from;
            }
        }
    }
    swaps
}

/// Stable sorting with one copy of the sorting code for all item types.
pub trait SortShared<T> {
    fn shared_sort_by(&mut self, compare: impl FnMut(&T, &T) -> Ordering);

    fn shared_sort_by_key<K: Ord>(&mut self, mut key: impl FnMut(&T) -> K) {
        self.shared_sort_by(|a, b| key(a).cmp(&key(b)));
    }

    fn shared_sort(&mut self)
    where
        T: Ord,
    {
        self.shared_sort_by(T::cmp);
    }
}

impl<T> SortShared<T> for [T] {
    fn shared_sort_by(&mut self, mut compare: impl FnMut(&T, &T) -> Ordering) {
        for (a, b) in swaps(self.len(), &mut |a, b| compare(&self[a], &self[b])) {
            self.swap(a, b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_as_std() {
        for len in 0..200u64 {
            let mut ours: Vec<(u64, u64)> = (0..len).map(|i| ((i * 7919 + len) % 13, i)).gather();
            let mut theirs = ours.clone();
            ours.shared_sort_by_key(|item| item.0);
            theirs.sort_by_key(|item| item.0);
            assert_eq!(ours, theirs);
        }
    }
}
