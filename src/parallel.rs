//! One loop over many things on several threads.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

thread_local! {
    static IS_WORKER: Cell<bool> = const { Cell::new(false) };
}

/// Calls `work` for every item and gives the results in the order of the items.
/// Inside of another call it uses no threads of its own, so that there are
/// never more than a few programs at work.
pub(crate) fn map<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    const MOST: usize = 8;
    if items.len() < 2 || IS_WORKER.get() {
        return items.iter().map(work).collect();
    }
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MOST)
        .min(items.len());
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                IS_WORKER.set(true);
                while let Some((index, item)) = {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    items.get(index).map(|item| (index, item))
                } {
                    let result = work(item);
                    results
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((index, result));
                }
            });
        }
    });
    let mut results = results
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn works_inside_of_itself() {
        let items = [1, 2, 3];
        let nested = super::map(&items, |one| super::map(&items, |two| one * two));
        assert_eq!(nested, [[1, 2, 3], [2, 4, 6], [3, 6, 9]]);
    }

    #[test]
    fn keeps_the_order() {
        let items: Vec<u32> = (0..1000).collect();
        let doubled = super::map(&items, |item| item * 2);
        assert!(doubled.iter().zip(&items).all(|(two, one)| *two == one * 2));
        assert_eq!(super::map(&[], |item: &u32| *item), [] as [u32; 0]);
    }
}
