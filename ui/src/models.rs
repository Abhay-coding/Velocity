use slint::{Model, ModelRc, VecModel};

/// Changes a list only where it differs. Rows that stay keep their place on screen and their motion.
pub(crate) fn sync<T: Clone + PartialEq + 'static>(model: &VecModel<T>, next: Vec<T>, same: impl Fn(&T, &T) -> bool) {
    for (at, item) in next.iter().enumerate() {
        while let Some(old) = model.row_data(at) {
            if same(&old, item) || !next[at..].iter().all(|later| !same(&old, later)) {
                break;
            }
            model.remove(at);
        }
        match model.row_data(at) {
            Some(old) if same(&old, item) => {
                if old != *item {
                    model.set_row_data(at, item.clone());
                }
            }
            _ => model.insert(at, item.clone()),
        }
    }
    while model.row_count() > next.len() {
        model.remove(model.row_count() - 1);
    }
}

/// The list behind a property when it is one of ours, or a new one that the caller has to set.
pub(crate) fn with_rows<T: Clone + 'static>(rows: ModelRc<T>, change: impl FnOnce(&VecModel<T>)) -> ModelRc<T> {
    if let Some(model) = rows.as_any().downcast_ref::<VecModel<T>>() {
        change(model);
        return rows;
    }
    let model = VecModel::default();
    change(&model);
    ModelRc::new(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_takes_any_other_order_and_keeps_what_stays() {
        let model = VecModel::from(vec![(1, 'a'), (2, 'b'), (3, 'c'), (4, 'd')]);
        let same = |old: &(i32, char), new: &(i32, char)| old.0 == new.0;
        for next in [vec![(1, 'a'), (4, 'd')], vec![(1, 'x'), (9, 'n'), (4, 'd')], vec![(4, 'd'), (1, 'x')], vec![(5, 'e')], vec![], vec![(1, 'a'), (2, 'b')]] {
            sync(&model, next.clone(), same);
            assert_eq!(model.iter().collect::<Vec<_>>(), next);
        }
    }
}
