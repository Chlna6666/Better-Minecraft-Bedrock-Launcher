use std::{collections::HashMap, rc::Rc};
use gpui::*;

/// One retained entity per row on the current presentation page. Equal
/// properties do not dirty the row; geometry changes may still relocate it.
pub(in crate::ui::views::download) struct RowView<T> {
    props: T,
    render_row: fn(&T, &mut Window, &mut App) -> AnyElement,
}

impl<T: 'static> Render for RowView<T> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        (self.render_row)(&self.props, window, cx)
    }
}

pub(in crate::ui::views::download) struct Rows<T> {
    rows: Rc<[Entity<RowView<T>>]>,
}

impl<T> Default for Rows<T> {
    fn default() -> Self { Self { rows: Rc::from([]) } }
}

impl<T: PartialEq + 'static> Rows<T> {
    pub(in crate::ui::views::download) fn update<K: Eq + std::hash::Hash>(
        &mut self, next: Vec<T>, key: impl Fn(&T) -> K,
        render_row: fn(&T, &mut Window, &mut App) -> AnyElement,
        cx: &mut App,
    ) -> Rc<[Entity<RowView<T>>]> {
        if self.rows.len() == next.len()
            && self.rows.iter().zip(&next).all(|(row, props)| &row.read(cx).props == props)
        {
            return self.rows.clone();
        }
        let mut previous = self.rows.iter()
            .map(|row| (key(&row.read(cx).props), row.clone()))
            .collect::<HashMap<_, _>>();
        self.rows = next.into_iter().map(|props| {
            if let Some(row) = previous.remove(&key(&props)) {
                if row.read(cx).props != props {
                    row.update(cx, |row, cx| { row.props = props; cx.notify(); });
                }
                row
            } else {
                cx.new(|_| RowView { props, render_row })
            }
        }).collect::<Vec<_>>().into();
        self.rows.clone()
    }
}
