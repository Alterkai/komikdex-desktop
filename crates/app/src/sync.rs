//! Bringing a Slint model up to date row by row, so that rows which stay keep
//! their widgets: focus, scrolling and half-typed text survive.

use slint::{Model, VecModel};

/// What [`sync`] needs from a model.
pub trait Rows<T> {
    fn get(&self, index: usize) -> Option<T>;
    fn len(&self) -> usize;
    fn set(&self, index: usize, row: T);
    fn insert(&self, index: usize, row: T);
    fn remove(&self, index: usize);
}

impl<T: Clone + 'static> Rows<T> for VecModel<T> {
    fn get(&self, index: usize) -> Option<T> {
        self.row_data(index)
    }
    fn len(&self) -> usize {
        self.row_count()
    }
    fn set(&self, index: usize, row: T) {
        self.set_row_data(index, row);
    }
    fn insert(&self, index: usize, row: T) {
        VecModel::insert(self, index, row);
    }
    fn remove(&self, index: usize) {
        VecModel::remove(self, index);
    }
}

/// Makes `model` equal to `new`. A row is never turned into a row with another key.
pub fn sync<T: PartialEq>(model: &impl Rows<T>, new: Vec<T>, key: impl Fn(&T) -> &str) {
    let wanted: std::collections::HashSet<String> =
        new.iter().map(|row| key(row).to_string()).collect();
    let mut index = 0;
    while index < model.len() {
        match model.get(index) {
            Some(row) if wanted.contains(key(&row)) => index += 1,
            _ => model.remove(index),
        }
    }
    for (index, row) in new.into_iter().enumerate() {
        match model.get(index) {
            Some(old) if key(&old) == key(&row) => {
                if old != row {
                    model.set(index, row);
                }
            }
            _ => {
                // Moved rows are taken out of their old place first.
                let later = (index + 1..model.len())
                    .find(|&at| model.get(at).is_some_and(|old| key(&old) == key(&row)));
                if let Some(at) = later {
                    model.remove(at);
                }
                model.insert(index, row);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[derive(Default)]
    struct Recorder {
        rows: RefCell<Vec<(String, u32)>>,
        log: RefCell<Vec<String>>,
    }

    impl Rows<(String, u32)> for Recorder {
        fn get(&self, index: usize) -> Option<(String, u32)> {
            self.rows.borrow().get(index).cloned()
        }
        fn len(&self) -> usize {
            self.rows.borrow().len()
        }
        fn set(&self, index: usize, row: (String, u32)) {
            self.log.borrow_mut().push(format!("set {}", row.0));
            self.rows.borrow_mut()[index] = row;
        }
        fn insert(&self, index: usize, row: (String, u32)) {
            self.log.borrow_mut().push(format!("insert {}", row.0));
            self.rows.borrow_mut().insert(index, row);
        }
        fn remove(&self, index: usize) {
            let row = self.rows.borrow_mut().remove(index);
            self.log.borrow_mut().push(format!("remove {}", row.0));
        }
    }

    fn rows(list: &[(&str, u32)]) -> Vec<(String, u32)> {
        list.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    fn run(old: &[(&str, u32)], new: &[(&str, u32)]) -> Vec<String> {
        let model = Recorder::default();
        *model.rows.borrow_mut() = rows(old);
        sync(&model, rows(new), |row| &row.0);
        assert_eq!(*model.rows.borrow(), rows(new));
        model.log.take()
    }

    #[test]
    fn unchanged_rows_are_not_touched() {
        assert!(run(&[("a", 1), ("b", 2)], &[("a", 1), ("b", 2)]).is_empty());
    }

    #[test]
    fn only_the_changed_row_is_set() {
        assert_eq!(run(&[("a", 1), ("b", 2)], &[("a", 1), ("b", 3)]), ["set b"]);
    }

    #[test]
    fn rows_are_added_and_removed_in_place() {
        assert_eq!(
            run(
                &[("a", 1), ("b", 2), ("c", 3)],
                &[("a", 1), ("x", 9), ("c", 3)]
            ),
            ["remove b", "insert x"]
        );
    }

    #[test]
    fn a_moved_row_is_reinserted_rather_than_relabelled() {
        assert_eq!(
            run(&[("a", 1), ("b", 2)], &[("b", 2), ("a", 1)]),
            ["remove b", "insert b"]
        );
    }
}
