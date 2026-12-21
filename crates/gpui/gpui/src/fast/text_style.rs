// Copyright 2022-2025 Zed Industries, Inc.; Copyright 2026 Longbridge.
// SPDX-License-Identifier: Apache-2.0
// Adapted from longbridge/gpui-fast 1100a214532bdeac0282acd1c5c6d2062d8ab1a7.
//! The window's text style stack, which remembers the styles it resolves.

use crate::{TextAlign, TextStyle, TextStyleRefinement};
use refineable::Refineable;
use std::{cell::{Cell, RefCell}, rc::Rc};

/// The text style refinements pushed while drawing, as `Window` keeps them,
/// and the text styles they resolve to.
///
/// Every text element asks for the text style in effect where it is, which
/// refines the default style by every refinement on the stack, and gets a
/// copy of its own. Elements under the same refinements, like the cells of a
/// table, all ask for the same style, so the style resolved at each depth is
/// kept until the stack changes there, and handed out as an `Rc`.
pub(crate) struct TextStyleStack {
    refinements: Vec<TextStyleRefinement>,
    inherited: Option<Rc<TextStyle>>,
    // Default style changes invalidate even suspended deferred-draw stacks.
    generation: Cell<u32>,
    /// `resolved[i]`, when known, is the default text style refined by the
    /// first `i` refinements. It always holds one more entry than
    /// `refinements`.
    resolved: RefCell<Vec<Option<Rc<TextStyle>>>>,
    // A few sibling refinements at each depth recur in tabular and other UI.
    // Never intern them across unrelated parent objects or default generations.
    siblings: RefCell<Vec<smallvec::SmallVec<[SiblingStyle; 2]>>>,
}

struct SiblingStyle {
    parent: Rc<TextStyle>,
    refinement: TextStyleRefinement,
    resolved: Rc<TextStyle>,
}

impl Default for TextStyleStack {
    fn default() -> Self {
        Self {
            refinements: Vec::new(),
            inherited: None,
            generation: Cell::new(0),
            resolved: RefCell::new(vec![None]),
            siblings: RefCell::new(Vec::new()),
        }
    }
}

impl Clone for TextStyleStack {
    fn clone(&self) -> Self {
        Self {
            refinements: self.refinements.clone(),
            inherited: self.inherited.clone(),
            generation: self.generation.clone(),
            resolved: self.resolved.clone(),
            // This cache is optional; don't enlarge saved/deferred stacks.
            siblings: RefCell::new(Vec::new()),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.refinements.clone_from(&source.refinements);
        self.inherited.clone_from(&source.inherited);
        self.generation.set(source.generation.get());
        self.siblings.get_mut().clear();
        self.resolved
            .get_mut()
            .clone_from(&source.resolved.borrow());
    }
}

impl TextStyleStack {
    pub(crate) fn with_inherited(style: &TextStyle) -> Self {
        Self { inherited: Some(Rc::new(style.clone())), ..Self::default() }
    }

    pub(crate) fn push(&mut self, refinement: TextStyleRefinement) {
        self.refinements.push(refinement);
        self.resolved.get_mut().push(None);
    }

    /// Pops the refinement pushed last, dropping it where it lies rather
    /// than handing it back: nothing wants it, and it is 200-odd bytes.
    pub(crate) fn pop(&mut self) {
        if let Some(depth) = self.refinements.len().checked_sub(1) {
            self.refinements.truncate(depth);
            self.resolved.get_mut().truncate(depth + 1);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.refinements.clear();
        self.resolved.get_mut().truncate(1);
    }

    pub(crate) fn trim(&mut self, floor: usize, eager: bool) {
        let target = floor.max(self.refinements.len());
        if eager || self.refinements.capacity() > target.saturating_mul(4) {
            self.refinements.shrink_to(target);
        }
        let siblings = self.siblings.get_mut();
        if eager || siblings.len() > floor.max(self.refinements.len()).saturating_mul(4) {
            siblings.clear();
            siblings.shrink_to(floor);
        }
        let resolved = self.resolved.get_mut();
        let target = floor.max(resolved.len());
        if eager || resolved.capacity() > target.saturating_mul(4) {
            resolved.shrink_to(target);
        }
    }

    /// Fast paint-only path: the last refinement wins, without resolving or
    /// copying a full TextStyle. The window default can be customized.
    #[inline]
    pub(crate) fn text_align(&self, default: &TextStyle, generation: u32) -> TextAlign {
        if self.generation.get() == generation {
            if let Some(style) = self.resolved.borrow().last().and_then(Option::as_ref) {
                return style.text_align;
            }
        }
        self.refinements.iter().rev()
            .find_map(|refinement| refinement.text_align)
            .unwrap_or_else(|| self.inherited.as_deref().unwrap_or(default).text_align)
    }

    /// The default text style refined by every refinement on the stack, as
    /// `Window::text_style` returns it.
    pub(crate) fn resolve(&self, default: &TextStyle, generation: u32) -> Rc<TextStyle> {
        let mut resolved = self.resolved.borrow_mut();
        if self.generation.replace(generation) != generation {
            resolved.fill(None);
            self.siblings.borrow_mut().clear();
        }
        let depth = self.refinements.len();
        if let Some(style) = &resolved[depth] {
            return style.clone();
        }
        // Populate prefixes on the first read: a table commonly resolves a
        // cell before anything reads the surrounding row or content style.
        let from = resolved[..depth].iter().rposition(Option::is_some).unwrap_or(0);
        let mut style = resolved[from].get_or_insert_with(|| {
            self.inherited.clone().unwrap_or_else(|| Rc::new(default.clone()))
        }).clone();
        if from == depth { return style; }

        let mut cache = self.siblings.borrow_mut();
        if cache.len() < depth { cache.resize_with(depth, Default::default); }
        for index in from..depth {
            let refinement = &self.refinements[index];
            let siblings = &mut cache[index];
            let child = if let Some(hit) = siblings.iter().position(|entry| {
                Rc::ptr_eq(&entry.parent, &style) && &entry.refinement == refinement
            }) {
                siblings.swap(0, hit);
                siblings[0].resolved.clone()
            } else {
                // Clone directly into the new Rc allocation.
                let mut child = style.clone();
                Rc::make_mut(&mut child).refine(refinement);
                if siblings.len() == 2 { siblings.pop(); }
                siblings.insert(0, SiblingStyle {
                    parent: style,
                    refinement: refinement.clone(),
                    resolved: child.clone(),
                });
                child
            };
            resolved[index + 1] = Some(child.clone());
            style = child;
        }
        style
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_scopes_reuse_parent_resolution() {
        let mut stack = TextStyleStack::default();
        let default = TextStyle::default();
        stack.push(TextStyleRefinement::default());
        let parent = stack.resolve(&default, 0);
        stack.push(TextStyleRefinement::default());
        let _ = stack.resolve(&default, 0);
        stack.pop();
        assert!(Rc::ptr_eq(&parent, &stack.resolve(&default, 0)));
        stack.push(TextStyleRefinement::default());
        let _ = stack.resolve(&default, 0);
        stack.pop();
        assert!(Rc::ptr_eq(&parent, &stack.resolve(&default, 0)));
    }

    #[test]
    fn sibling_style_reuse_preserves_color_alignment_and_dpi_default_generation() {
        let mut stack = TextStyleStack::default();
        let mut default = TextStyle::default();
        // A recognized parent makes reuse optional and strictly identity-scoped.
        let _ = stack.resolve(&default, 0);
        let red = TextStyleRefinement {
            color: Some(crate::rgb(0xff0000).into()),
            ..Default::default()
        };
        let right = TextStyleRefinement { text_align: Some(TextAlign::Right), ..Default::default() };
        stack.push(red.clone());
        let first = stack.resolve(&default, 0);
        stack.pop();
        stack.push(right.clone());
        let aligned = stack.resolve(&default, 0);
        assert_eq!(aligned.text_align, TextAlign::Right);
        assert_eq!(aligned.color, default.color);
        stack.pop();
        stack.push(red.clone());
        assert!(Rc::ptr_eq(&first, &stack.resolve(&default, 0)));
        default.font_family = "different default".into();
        let changed = stack.resolve(&default, 1);
        assert!(!Rc::ptr_eq(&first, &changed));
        assert_eq!(changed.color, first.color);
        assert_eq!(changed.font_family, default.font_family);
        assert_eq!(changed.text_align, default.text_align);
        stack.pop();

        stack.push(right);
        let _ = stack.resolve(&default, 1);
        stack.push(red);
        let nested = stack.resolve(&default, 1);
        assert_eq!(nested.text_align, TextAlign::Right);
        assert_eq!(nested.color, first.color);
    }


    #[test]
    fn two_sibling_slots_match_uncached_resolution_across_scopes() {
        let mut stack = TextStyleStack::default();
        let mut expected = Vec::new();
        let mut default = TextStyle::default();
        let mut style_generation = 0;
        let mut seed = 13u32;
        for step in 0..768 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            match (seed >> 27) % 5 {
                0 if !expected.is_empty() => {
                    stack.pop();
                    expected.pop();
                }
                1 if step % 23 == 0 => {
                    stack.clear();
                    expected.clear();
                    style_generation += 1;
                    default.font_family = format!("font-{style_generation}").into();
                }
                _ if expected.len() < 8 => {
                    let refine = match (seed >> 24) % 4 {
                        0 => TextStyleRefinement {
                            font_size: Some(crate::px(14.).into()),
                            color: Some(crate::rgb(0x234567).into()),
                            ..Default::default()
                        },
                        1 => TextStyleRefinement {
                            white_space: Some(crate::WhiteSpace::Nowrap),
                            text_align: Some(TextAlign::Right),
                            ..Default::default()
                        },
                        2 => TextStyleRefinement {
                            font_family: Some("fallback-font".into()),
                            text_align: Some(TextAlign::Center),
                            ..Default::default()
                        },
                        _ => TextStyleRefinement::default(),
                    };
                    expected.push(refine.clone());
                    stack.push(refine);
                }
                _ => {}
            }
            // Some ancestors are never read directly before the children.
            if seed & 3 != 0 {
                let mut reference = default.clone();
                for refine in &expected { reference.refine(refine); }
                assert_eq!(*stack.resolve(&default, style_generation), reference);
                assert_eq!(stack.text_align(&default, style_generation), reference.text_align);
                if step % 37 == 0 {
                    let saved = stack.clone();
                    assert_eq!(*saved.resolve(&default, style_generation), reference);
                }
            }
        }
    }

    #[test]
    fn deferred_stack_invalidates_on_default_generation_change() {
        let mut stack = TextStyleStack::default();
        let default = TextStyle::default();
        stack.push(TextStyleRefinement::default());
        let old = stack.resolve(&default, 0);
        let deferred = stack.clone();
        assert!(Rc::ptr_eq(&old, &deferred.resolve(&default, 0)));
        assert!(!Rc::ptr_eq(&old, &deferred.resolve(&default, 1)));
    }
}
