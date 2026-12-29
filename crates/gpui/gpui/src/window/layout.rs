use super::*;

#[inline]
fn snap_measured_size_to_device_pixels(measured: Size<Pixels>, scale_factor: f32) -> Size<Pixels> {
    measured.map(|axis| {
        let device_pixels = (axis.0.max(0.0) * scale_factor).ceil();
        Pixels(device_pixels / scale_factor)
    })
}

impl Window {
    /// Add a node to the layout tree for the current frame. Takes the `Style` of the element for which
    /// layout is being requested, along with the layout ids of any children. This method is called during
    /// calls to the [`Element::request_layout`] trait method and enables any element to participate in layout.
    ///
    /// This method should only be called as part of the request_layout or prepaint phase of element drawing.
    #[must_use]
    pub fn request_layout(
        &mut self,
        style: Style,
        children: impl IntoIterator<Item = LayoutId>,
        cx: &mut App,
    ) -> LayoutId {
        cx.layout_id_buffer.clear();
        cx.layout_id_buffer.extend(children);
        self.request_layout_slice(&style, &cx.layout_id_buffer)
    }

    /// Borrows already collected child IDs, as GPUI Fast does for Div.
    pub(crate) fn request_layout_slice(&mut self, style: &Style, children: &[LayoutId]) -> LayoutId {
        self.invalidator.debug_assert_prepaint();
        let rem_size = self.rem_size();
        let scale_factor = self.scale_factor();

        let owner = crate::fast::layout_key::layout_key(self);
        let lingers = crate::fast::layout_key::is_laying_out_list_row(self);
        self.layout_engine.as_mut().unwrap().request_layout(
            owner,
            lingers,
            style,
            rem_size,
            scale_factor,
            children,
        )
    }

    /// Add a node to the layout tree for the current frame. Instead of taking a `Style` and children,
    /// this variant takes a function that is invoked during layout so you can use arbitrary logic to
    /// determine the element's size. One place this is used internally is when measuring text.
    ///
    /// The given closure is invoked at layout time with the known dimensions and available space and
    /// returns a `Size`.
    ///
    /// This method should only be called as part of the request_layout or prepaint phase of element drawing.
    pub fn request_measured_layout<
        F: FnMut(Size<Option<Pixels>>, Size<AvailableSpace>, &mut Window, &mut App) -> Size<Pixels>
            + 'static,
    >(
        &mut self,
        style: Style,
        mut measure: F,
    ) -> LayoutId {
        self.invalidator.debug_assert_prepaint();

        let rem_size = self.rem_size();
        let scale_factor = self.scale_factor();
        let owner = crate::fast::layout_key::layout_key(self);
        let lingers = crate::fast::layout_key::is_laying_out_list_row(self);
        self.layout_engine
            .as_mut()
            .unwrap()
            .request_measured_layout(
                owner,
                lingers,
                style,
                rem_size,
                scale_factor,
                move |known, available, window, cx| {
                    snap_measured_size_to_device_pixels(
                        measure(known, available, window, cx),
                        scale_factor,
                    )
                },
            )
    }

    /// Adopt plain text from its native slot before requesting the new node.
    pub(crate) fn previous_plain_text(&mut self) -> Option<crate::TextLayout> {
        let owner = crate::fast::layout_key::layout_key(self)?;
        self.layout_engine.as_mut()?.previous_plain_text(&owner)
    }

    pub(crate) fn set_plain_text(&mut self, id: LayoutId, state: crate::TextLayout) {
        self.layout_engine.as_mut().expect("layout engine installed").set_plain_text(id, state);
    }

    /// Native, constraint-dependent size measurement without a hash or closure.
    pub(crate) fn request_size_layout(
        &mut self,
        style: Style,
        input: crate::layout::SizeMeasurement,
    ) -> LayoutId {
        self.invalidator.debug_assert_prepaint();
        let rem_size = self.rem_size();
        let scale_factor = self.scale_factor();
        let owner = crate::fast::layout_key::layout_key(self);
        let lingers = crate::fast::layout_key::is_laying_out_list_row(self);
        self.layout_engine.as_mut().unwrap().request_size_layout(
            owner,
            lingers,
            style,
            rem_size,
            scale_factor,
            input,
        )
    }

    pub(crate) fn request_intrinsic_text_size(&mut self, measured: Size<Pixels>) -> LayoutId {
        self.invalidator.debug_assert_prepaint();
        let rem_size = self.rem_size();
        let scale_factor = self.scale_factor();
        let owner = crate::fast::layout_key::layout_key(self);
        let lingers = crate::fast::layout_key::is_laying_out_list_row(self);
        self.layout_engine.as_mut().unwrap().request_intrinsic_text_size(
            owner, lingers, rem_size, scale_factor, measured,
        )
    }

    pub(crate) fn request_default_measured_layout<
        F: FnMut(Size<Option<Pixels>>, Size<AvailableSpace>, &mut Window, &mut App) -> Size<Pixels>
            + 'static,
    >(
        &mut self,
        key: Option<crate::layout::MeasurementKey>,
        replayable: bool,
        state_ready: bool,
        mut measure: F,
    ) -> LayoutId {
        self.invalidator.debug_assert_prepaint();

        let rem_size = self.rem_size();
        let scale_factor = self.scale_factor();
        let owner = crate::fast::layout_key::layout_key(self);
        let lingers = crate::fast::layout_key::is_laying_out_list_row(self);
        self.layout_engine
            .as_mut()
            .unwrap()
            .request_default_measured_layout(
                owner,
                lingers,
                rem_size,
                scale_factor,
                key,
                replayable,
                state_ready,
                move |known, available, window, cx| {
                    snap_measured_size_to_device_pixels(
                        measure(known, available, window, cx),
                        scale_factor,
                    )
                },
            )
    }

    /// Compute the layout for the given id within the given available space.
    /// This method is called for its side effect, typically by the framework prior to painting.
    /// After calling it, you can request the bounds of the given layout node id or any descendant.
    ///
    /// This method should only be called as part of the prepaint phase of element drawing.
    pub fn compute_layout(
        &mut self,
        layout_id: LayoutId,
        available_space: Size<AvailableSpace>,
        cx: &mut App,
    ) {
        self.invalidator.debug_assert_prepaint();

        if self
            .last_generation_stats
            .deadline_remaining_at_layout_start_us
            .is_none()
        {
            self.last_generation_stats
                .deadline_remaining_at_layout_start_us =
                super::draw::deadline_remaining_micros(self.draw_deadline);
        }

        let mut layout_engine = self.layout_engine.take().unwrap();
        layout_engine.compute_layout(layout_id, available_space, self, cx);
        self.layout_engine = Some(layout_engine);
    }

    pub(crate) fn relayout_retained_root(
        &mut self,
        id: LayoutId,
        available_space: Size<AvailableSpace>,
        cx: &mut App,
    ) -> bool {
        self.invalidator.debug_assert_prepaint();
        let mut engine = self.layout_engine.take().expect("layout engine installed");
        let changed = engine.relayout_retained_root(id, available_space, self, cx);
        self.layout_engine = Some(engine);
        changed
    }

    pub(crate) fn settle_text_measure(&mut self, id: LayoutId, cx: &mut App) {
        let mut engine = self.layout_engine.take().expect("layout engine installed");
        engine.settle_text_measure(id, self, cx);
        self.layout_engine = Some(engine);
    }

    /// Native layout geometry used to certify retained-view replay. It omits
    /// scroll offset, which is independently tracked by RetainedPaintContext.
    pub(crate) fn view_layout_geometry(&mut self, id: LayoutId) -> Option<[f32; 4]> {
        self.layout_engine.as_mut()?.unrounded_geometry(id)
    }

    /// Obtain the bounds computed for the given LayoutId relative to the window. This method will usually be invoked by
    /// GPUI itself automatically in order to pass your element its `Bounds` automatically.
    ///
    /// This method should only be called as part of element drawing.
    pub fn layout_bounds(&mut self, layout_id: LayoutId) -> Bounds<Pixels> {
        self.invalidator.debug_assert_prepaint();

        let scale_factor = self.scale_factor();
        let mut bounds = self
            .layout_engine
            .as_mut()
            .unwrap()
            .layout_bounds(layout_id, scale_factor)
            .map(Into::into);
        bounds.origin += self.element_offset();
        bounds
    }

}
