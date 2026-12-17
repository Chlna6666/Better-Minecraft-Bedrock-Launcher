use super::*;

pub(super) fn transition(control: AnimationControl, reduced: bool) -> (f32, f32, Animation) {
    let (from, to, duration, easing) = if control.closing_started_at.is_some() {
        (control.closing_from, 0.0, CLOSE_DURATION, Easing::InCubic)
    } else {
        (0.0, 1.0, OPEN_DURATION, Easing::OutCubic)
    };
    if reduced {
        return (to, to, crate::ui::animation::settled_animation());
    }
    let animation = Animation::from_spec(
        AnimationSpec::new(duration)
            .ease(easing)
            .fill_mode(FillMode::Forwards),
    );
    (from, to, animation)
}

pub(super) fn backdrop(background: Hsla, from: f32, to: f32, animation: Animation) -> Div {
    div().absolute().inset_0().occlude().child(
        backdrop_surface(background)
            .with_visual_animation(
                "dismissible-modal-backdrop",
                animation.with_property(AnimationProperty::opacity(from, to)),
            )
            .expect("opacity is a declared presentation property"),
    )
}
