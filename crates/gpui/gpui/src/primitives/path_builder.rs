use anyhow::Error;
use etagere::euclid::{Point2D, Vector2D};
use lyon::geom::Angle;
use lyon::math::{Vector, vector};
use lyon::path::traits::SvgPathBuilder;
use lyon::path::{ArcFlags, Polygon};
use lyon::tessellation::{
    BuffersBuilder, FillTessellator, FillVertex, StrokeTessellator, StrokeVertex, TessellationResult,
    VertexBuffers,
};

pub use lyon::math::Transform;
pub use lyon::tessellation::{FillOptions, FillRule, StrokeOptions};

use super::path::PathVertex;
use crate::{Bounds, Path, Pixels, Point, point, px};
use std::{cell::Cell, sync::Arc};

type IndexedPath = VertexBuffers<lyon::math::Point, u16>;

// Keep one small intermediate mesh per tessellating thread. Large paths own
// their temporary allocation only until their expanded geometry is produced.
const MAX_RETAINED_MESH_BYTES: usize = 16 * 1024;
thread_local! {
    static INDEXED_PATH: Cell<Option<IndexedPath>> = const { Cell::new(None) };
}

/// Style of the PathBuilder
pub enum PathStyle {
    /// Stroke style
    Stroke(StrokeOptions),
    /// Fill style
    Fill(FillOptions),
}

/// A [`Path`] builder.
pub struct PathBuilder {
    raw: lyon::path::builder::WithSvg<lyon::path::BuilderImpl>,
    transform: Option<lyon::math::Transform>,
    /// PathStyle of the PathBuilder
    pub style: PathStyle,
    dash_array: Option<Vec<Pixels>>,
}

impl From<lyon::path::Builder> for PathBuilder {
    fn from(builder: lyon::path::Builder) -> Self {
        Self {
            raw: builder.with_svg(),
            ..Default::default()
        }
    }
}

impl From<lyon::path::builder::WithSvg<lyon::path::BuilderImpl>> for PathBuilder {
    fn from(raw: lyon::path::builder::WithSvg<lyon::path::BuilderImpl>) -> Self {
        Self {
            raw,
            ..Default::default()
        }
    }
}

impl From<lyon::math::Point> for Point<Pixels> {
    fn from(p: lyon::math::Point) -> Self {
        point(px(p.x), px(p.y))
    }
}

impl From<Point<Pixels>> for lyon::math::Point {
    fn from(p: Point<Pixels>) -> Self {
        lyon::math::point(p.x.0, p.y.0)
    }
}

impl From<Point<Pixels>> for Vector {
    fn from(p: Point<Pixels>) -> Self {
        vector(p.x.0, p.y.0)
    }
}

impl From<Point<Pixels>> for Point2D<f32, Pixels> {
    fn from(p: Point<Pixels>) -> Self {
        Point2D::new(p.x.0, p.y.0)
    }
}

impl Default for PathBuilder {
    fn default() -> Self {
        Self {
            raw: lyon::path::Path::builder().with_svg(),
            style: PathStyle::Fill(FillOptions::default()),
            transform: None,
            dash_array: None,
        }
    }
}

impl PathBuilder {
    /// Creates a new [`PathBuilder`] to build a Stroke path.
    pub fn stroke(width: Pixels) -> Self {
        Self {
            style: PathStyle::Stroke(StrokeOptions::default().with_line_width(width.0)),
            ..Self::default()
        }
    }

    /// Creates a new [`PathBuilder`] to build a Fill path.
    pub fn fill() -> Self {
        Self::default()
    }

    /// Sets the style of the [`PathBuilder`].
    pub fn with_style(self, style: PathStyle) -> Self {
        Self { style, ..self }
    }

    /// Sets the dash array of the [`PathBuilder`].
    ///
    /// [MDN](https://developer.mozilla.org/en-US/docs/Web/SVG/Reference/Attribute/stroke-dasharray)
    pub fn dash_array(mut self, dash_array: &[Pixels]) -> Self {
        // If an odd number of values is provided, then the list of values is repeated to yield an even number of values.
        // Thus, 5,3,2 is equivalent to 5,3,2,5,3,2.
        let array = if dash_array.len() % 2 == 1 {
            let mut new_dash_array = dash_array.to_vec();
            new_dash_array.extend_from_slice(dash_array);
            new_dash_array
        } else {
            dash_array.to_vec()
        };

        self.dash_array = Some(array);
        self
    }

    /// Move the current point to the given point.
    #[inline]
    pub fn move_to(&mut self, to: Point<Pixels>) {
        self.raw.move_to(to.into());
    }

    /// Draw a straight line from the current point to the given point.
    #[inline]
    pub fn line_to(&mut self, to: Point<Pixels>) {
        self.raw.line_to(to.into());
    }

    /// Draw a curve from the current point to the given point, using the given control point.
    #[inline]
    pub fn curve_to(&mut self, to: Point<Pixels>, ctrl: Point<Pixels>) {
        self.raw.quadratic_bezier_to(ctrl.into(), to.into());
    }

    /// Adds a cubic Bézier to the [`Path`] given its two control points
    /// and its end point.
    #[inline]
    pub fn cubic_bezier_to(
        &mut self,
        to: Point<Pixels>,
        control_a: Point<Pixels>,
        control_b: Point<Pixels>,
    ) {
        self.raw
            .cubic_bezier_to(control_a.into(), control_b.into(), to.into());
    }

    /// Adds an elliptical arc.
    pub fn arc_to(
        &mut self,
        radii: Point<Pixels>,
        x_rotation: Pixels,
        large_arc: bool,
        sweep: bool,
        to: Point<Pixels>,
    ) {
        self.raw.arc_to(
            radii.into(),
            Angle::degrees(x_rotation.into()),
            ArcFlags { large_arc, sweep },
            to.into(),
        );
    }

    /// Equivalent to `arc_to` in relative coordinates.
    pub fn relative_arc_to(
        &mut self,
        radii: Point<Pixels>,
        x_rotation: Pixels,
        large_arc: bool,
        sweep: bool,
        to: Point<Pixels>,
    ) {
        self.raw.relative_arc_to(
            radii.into(),
            Angle::degrees(x_rotation.into()),
            ArcFlags { large_arc, sweep },
            to.into(),
        );
    }

    /// Adds a polygon.
    pub fn add_polygon(&mut self, points: &[Point<Pixels>], is_closed: bool) {
        let points = points.iter().copied().map(|p| p.into()).collect::<Vec<_>>();
        self.raw.add_polygon(Polygon {
            points: points.as_ref(),
            closed: is_closed,
        });
    }

    /// Close the current sub-path.
    #[inline]
    pub fn close(&mut self) {
        self.raw.close();
    }

    /// Applies a transform to the path.
    #[inline]
    pub fn transform(&mut self, transform: Transform) {
        self.transform = Some(transform);
    }

    /// Applies a translation to the path.
    #[inline]
    pub fn translate(&mut self, to: Point<Pixels>) {
        if let Some(transform) = self.transform {
            self.transform = Some(transform.then_translate(Vector2D::new(to.x.0, to.y.0)));
        } else {
            self.transform = Some(Transform::translation(to.x.0, to.y.0))
        }
    }

    /// Applies a scale to the path.
    #[inline]
    pub fn scale(&mut self, scale: f32) {
        if let Some(transform) = self.transform {
            self.transform = Some(transform.then_scale(scale, scale));
        } else {
            self.transform = Some(Transform::scale(scale, scale));
        }
    }

    /// Applies a rotation to the path.
    ///
    /// The `angle` is in degrees value in the range 0.0 to 360.0.
    #[inline]
    pub fn rotate(&mut self, angle: f32) {
        let radians = angle.to_radians();
        if let Some(transform) = self.transform {
            self.transform = Some(transform.then_rotate(Angle::radians(radians)));
        } else {
            self.transform = Some(Transform::rotation(Angle::radians(radians)));
        }
    }

    /// Builds into a [`Path`].
    #[inline]
    pub fn build(self) -> Result<Path<Pixels>, Error> {
        let path = if let Some(transform) = self.transform {
            self.raw.build().transformed(&transform)
        } else {
            self.raw.build()
        };

        match self.style {
            PathStyle::Stroke(options) => Self::tessellate_stroke(self.dash_array, &path, &options),
            PathStyle::Fill(options) => Self::tessellate_fill(&path, &options),
        }
    }

    fn tessellate_fill(
        path: &lyon::path::Path,
        options: &FillOptions,
    ) -> Result<Path<Pixels>, Error> {
        Self::tessellate(|buffers| {
            FillTessellator::new().tessellate_path(
                path,
                options,
                &mut BuffersBuilder::new(buffers, |vertex: FillVertex| vertex.position()),
            )
        })
    }

    fn tessellate_stroke(
        dash_array: Option<Vec<Pixels>>,
        path: &lyon::path::Path,
        options: &StrokeOptions,
    ) -> Result<Path<Pixels>, Error> {
        let path = if let Some(dash_array) = dash_array {
            let measurements = lyon::algorithms::measure::PathMeasurements::from_path(path, 0.01);
            let mut sampler = measurements
                .create_sampler(path, lyon::algorithms::measure::SampleType::Normalized);
            let mut builder = lyon::path::Path::builder();

            let total_length = sampler.length();
            let dash_array_len = dash_array.len();
            let mut pos = 0.;
            let mut dash_index = 0;
            while pos < total_length {
                let dash_length = dash_array[dash_index % dash_array_len].0;
                let next_pos = (pos + dash_length).min(total_length);
                if dash_index % 2 == 0 {
                    let start = pos / total_length;
                    let end = next_pos / total_length;
                    sampler.split_range(start..end, &mut builder);
                }
                pos = next_pos;
                dash_index += 1;
            }

            &builder.build()
        } else {
            path
        };

        Self::tessellate(|buffers| {
            StrokeTessellator::new().tessellate_path(
                path,
                options,
                &mut BuffersBuilder::new(buffers, |vertex: StrokeVertex| vertex.position()),
            )
        })
    }

    fn tessellate(
        build: impl FnOnce(&mut IndexedPath) -> TessellationResult,
    ) -> Result<Path<Pixels>, Error> {
        let mut buffers = INDEXED_PATH.take().unwrap_or_else(VertexBuffers::new);
        build(&mut buffers)?;
        let path = Self::expand_mesh(&buffers);
        let bytes = buffers.vertices.capacity() * std::mem::size_of::<lyon::math::Point>()
            + buffers.indices.capacity() * std::mem::size_of::<u16>();
        if bytes <= MAX_RETAINED_MESH_BYTES {
            buffers.vertices.clear();
            buffers.indices.clear();
            INDEXED_PATH.set(Some(buffers));
        }
        Ok(path)
    }

    /// Builds a [`Path`] from a [`lyon::tessellation::VertexBuffers`].
    pub fn build_path(buffers: VertexBuffers<lyon::math::Point, u16>) -> Path<Pixels> {
        Self::expand_mesh(&buffers)
    }

    fn expand_mesh(buffers: &IndexedPath) -> Path<Pixels> {
        if buffers.vertices.is_empty() {
            return Path::new(Point::default());
        }

        let mut path = Path::new(buffers.vertices[0].into());
        let triangle_count = buffers.indices.len() / 3;
        let mut bounds = path.bounds;
        // The tessellator has fixed the triangle order. Expand its indices
        // with one mutable borrow of the unique vertex buffer, preserving
        // the same bounds fold as an equivalent sequence of push_triangle calls.
        Arc::make_mut(&mut path.vertices).extend(
            buffers.indices[..triangle_count * 3].iter().map(|&index| {
                let xy_position = buffers.vertices[usize::from(index)].into();
                bounds = bounds.union(&Bounds::new(xy_position, Default::default()));
                PathVertex {
                    xy_position,
                    st_position: point(0., 1.),
                }
            }),
        );
        path.bounds = bounds;
        path.geometry_generation.0 = triangle_count as u64;
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_mesh_preserves_triangle_order_bounds_and_generation() {
        let buffers = VertexBuffers {
            vertices: vec![
                lyon::math::point(0.75, 0.125),
                lyon::math::point(-1.25, 2.75),
                lyon::math::point(2.25, -1.75),
                lyon::math::point(3.75, 4.25),
            ],
            indices: vec![3, 1, 2, 2, 0, 3, 1],
        };
        let mut expected = Path::new(buffers.vertices[0].into());
        for triangle in buffers.indices.chunks_exact(3) {
            let vertex = |i| buffers.vertices[usize::from(i)].into();
            let st = point(0., 1.);
            expected.push_triangle(
                (vertex(triangle[0]), vertex(triangle[1]), vertex(triangle[2])),
                (st, st, st),
            );
        }
        let actual = PathBuilder::build_path(buffers);
        assert_eq!(actual.vertices, expected.vertices);
        assert_eq!(actual.bounds, expected.bounds);
        assert_eq!(actual.geometry_generation, expected.geometry_generation);
    }

    #[test]
    fn repeated_tessellation_keeps_only_small_empty_scratch() {
        for width in [1., 3.] {
            let mut path = PathBuilder::stroke(px(1.));
            path.move_to(point(px(2.), px(2.)));
            path.line_to(point(px(12.), px(8.)));
            let raw = path.raw.build();
            let options = StrokeOptions::default().with_line_width(width);
            let mut buffers = VertexBuffers::new();
            StrokeTessellator::new()
                .tessellate_path(
                    &raw,
                    &options,
                    &mut BuffersBuilder::new(&mut buffers, |vertex: StrokeVertex| vertex.position()),
                )
                .unwrap();
            let expected = PathBuilder::build_path(buffers);
            let actual = PathBuilder::tessellate_stroke(None, &raw, &options).unwrap();
            assert_eq!(actual.vertices, expected.vertices);
            assert_eq!(actual.bounds, expected.bounds);
            assert_eq!(actual.geometry_generation, expected.geometry_generation);
            let scratch = INDEXED_PATH.take().expect("a small path keeps its mesh buffers");
            assert!(scratch.vertices.is_empty() && scratch.indices.is_empty());
            INDEXED_PATH.set(Some(scratch));
        }
        PathBuilder::tessellate(|mesh| {
            mesh.indices.reserve(MAX_RETAINED_MESH_BYTES);
            Ok(())
        })
        .unwrap();
        assert!(INDEXED_PATH.take().is_none());
    }
}
