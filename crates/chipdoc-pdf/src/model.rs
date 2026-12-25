/// Bounding box in top-down PDF page coordinates (`y0 <= y1`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BBox {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl BBox {
    /// Constructs a normalized bounding box clamping non-finite coordinates to `0.0`.
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        let ax0 = sanitize_coord(x0);
        let ay0 = sanitize_coord(y0);
        let ax1 = sanitize_coord(x1);
        let ay1 = sanitize_coord(y1);
        Self {
            x0: ax0.min(ax1),
            y0: ay0.min(ay1),
            x1: ax0.max(ax1),
            y1: ay0.max(ay1),
        }
    }

    /// Returns the horizontal span width.
    pub fn width(&self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }

    /// Returns the vertical span height.
    pub fn height(&self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }

    /// Returns the vertical midpoint.
    pub fn center_y(&self) -> f32 {
        (self.y0 + self.y1) * 0.5
    }

    /// Returns the horizontal midpoint.
    pub fn center_x(&self) -> f32 {
        (self.x0 + self.x1) * 0.5
    }

    /// Computes the union bounding box.
    pub fn union(&self, other: &Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }
}

fn sanitize_coord(v: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

/// Positioned text span extracted from a PDF page.
#[derive(Debug, Clone)]
pub struct TextSpan {
    pub text: String,
    pub bbox: BBox,
    pub font_size: f32,
    pub is_bold: bool,
}

/// Horizontal line assembled from vertically aligned spans.
#[derive(Debug, Clone)]
pub struct TextLine {
    pub text: String,
    pub bbox: BBox,
    pub font_size: f32,
    pub is_bold: bool,
    pub spans: Vec<TextSpan>,
}

/// Axis-aligned vector rule used for table cell grid reconstruction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridSegment {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub is_horizontal: bool,
}

/// Raw page primitives extracted by PDFium.
#[derive(Debug, Clone, Default)]
pub struct RawPageData {
    pub page_number: usize,
    pub width: f32,
    pub height: f32,
    pub spans: Vec<TextSpan>,
    pub grid_segments: Vec<GridSegment>,
}
