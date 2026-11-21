//! Keeping Slint models long-lived: a list that changes is brought in line with its new rows in
//! place, so the components Slint built for unchanged rows survive, with their state and
//! animations, and a changed row only updates.

use slint::{Model, VecModel};

/// Brings `model` in line with `rows`, matching rows by `key`: rows whose key is gone are
/// removed, new ones inserted where they belong, and a row whose key stays is set only when
/// `same` says it changed. A row that moved is removed and inserted again; the rows around it
/// stay. Rows with the same key match in order. UI thread only, like every model.
///
/// Takes time quadratic in the number of rows, meant for lists a person reads (windows,
/// workspaces, notifications), not for thousands of rows.
pub fn sync_rows<T: Clone + 'static, K: PartialEq>(
    model: &VecModel<T>,
    rows: &[T],
    key: impl Fn(&T) -> K,
    same: impl Fn(&T, &T) -> bool,
) {
    let keys: Vec<K> = rows.iter().map(&key).collect();
    for (index, (row, row_key)) in rows.iter().zip(&keys).enumerate() {
        loop {
            match model.row_data(index) {
                Some(current) if key(&current) == *row_key => {
                    if !same(&current, row) {
                        model.set_row_data(index, row.clone());
                    }
                    break;
                }
                // gone, or placed further up already
                Some(current)
                    if !keys
                        .get(index..)
                        .is_some_and(|rest| rest.contains(&key(&current))) =>
                {
                    model.remove(index);
                }
                _ => {
                    model.insert(index, row.clone());
                    break;
                }
            }
        }
    }
    while model.row_count() > rows.len() {
        model.remove(model.row_count() - 1);
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    type Row = Rc<(u32, &'static str)>;

    fn rows(rows: &[(u32, &'static str)]) -> Vec<Row> {
        rows.iter().copied().map(Rc::new).collect()
    }

    fn sync(model: &VecModel<Row>, new: &[(u32, &'static str)]) {
        sync_rows(model, &rows(new), |row| row.0, |a, b| a == b);
    }

    fn contents(model: &VecModel<Row>) -> Vec<(u32, &'static str)> {
        model.iter().map(|row| *row).collect()
    }

    #[test]
    fn unchanged_rows_stay_while_others_come_and_go() {
        let model = VecModel::from(rows(&[(1, "a"), (2, "b"), (3, "c")]));
        let first = model.row_data(0);
        let third = model.row_data(2);
        sync(&model, &[(0, "new"), (1, "a"), (3, "c"), (4, "d")]);
        assert_eq!(contents(&model), [(0, "new"), (1, "a"), (3, "c"), (4, "d")]);
        // the very rows from before, not equal copies set over them
        assert!(Rc::ptr_eq(&model.row_data(1).unwrap(), &first.unwrap()));
        assert!(Rc::ptr_eq(&model.row_data(2).unwrap(), &third.unwrap()));
    }

    #[test]
    fn a_changed_row_is_set_where_it_is() {
        let model = VecModel::from(rows(&[(1, "a"), (2, "b")]));
        sync(&model, &[(1, "a"), (2, "changed")]);
        assert_eq!(contents(&model), [(1, "a"), (2, "changed")]);
    }

    #[test]
    fn moved_rows_end_up_in_order() {
        let model = VecModel::from(rows(&[(1, "a"), (2, "b"), (3, "c")]));
        sync(&model, &[(3, "c"), (1, "a"), (2, "b")]);
        assert_eq!(contents(&model), [(3, "c"), (1, "a"), (2, "b")]);
        sync(&model, &[(2, "b"), (3, "c")]);
        assert_eq!(contents(&model), [(2, "b"), (3, "c")]);
    }

    #[test]
    fn a_row_moving_up_leaves_the_rows_after_it_alone() {
        let model = VecModel::from(rows(&[(1, "a"), (2, "b"), (3, "c"), (4, "d"), (5, "e")]));
        let before: Vec<_> = model.iter().collect();
        sync(&model, &[(3, "c"), (1, "a"), (2, "b"), (4, "d"), (5, "e")]);
        assert_eq!(
            contents(&model),
            [(3, "c"), (1, "a"), (2, "b"), (4, "d"), (5, "e")]
        );
        for (index, old) in [(1, 0), (2, 1), (3, 3), (4, 4)] {
            assert!(Rc::ptr_eq(&model.row_data(index).unwrap(), &before[old]));
        }
    }

    #[test]
    fn rows_sharing_a_key_match_in_order() {
        let model = VecModel::from(rows(&[(1, "a")]));
        sync(&model, &[(1, "a"), (1, "again"), (2, "b")]);
        assert_eq!(contents(&model), [(1, "a"), (1, "again"), (2, "b")]);
        sync(&model, &[]);
        assert_eq!(contents(&model), []);
    }
}
