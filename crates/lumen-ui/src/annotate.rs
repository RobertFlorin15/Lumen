use lumen_core::{AnnotationColor, AnnotationItem, AnnotationTool};

/// Non-destructive Screenshot Markup overlay state (`A`).
#[derive(Debug, Clone)]
pub struct AnnotateState {
    pub active: bool,
    pub tool: AnnotationTool,
    pub color: AnnotationColor,
    pub stroke_px: f32,
    pub items: Vec<AnnotationItem>,
    pub redo_stack: Vec<AnnotationItem>,
    pub draft: Option<AnnotationItem>,
    pub editing_text: Option<usize>,
}

impl Default for AnnotateState {
    fn default() -> Self {
        Self::new()
    }
}

impl AnnotateState {
    pub fn new() -> Self {
        Self {
            active: false,
            tool: AnnotationTool::Arrow,
            color: AnnotationColor::Red,
            stroke_px: 4.0,
            items: Vec::new(),
            redo_stack: Vec::new(),
            draft: None,
            editing_text: None,
        }
    }

    pub fn has_items(&self) -> bool {
        !self.items.is_empty()
    }

    pub fn commit(&mut self, item: AnnotationItem) {
        self.redo_stack.clear();
        self.items.push(item);
    }

    pub fn undo(&mut self) -> bool {
        self.editing_text = None;
        if let Some(item) = self.items.pop() {
            self.redo_stack.push(item);
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        self.editing_text = None;
        if let Some(item) = self.redo_stack.pop() {
            self.items.push(item);
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.redo_stack.clear();
        self.draft = None;
        self.editing_text = None;
    }

    pub fn cycle_stroke(&mut self) {
        self.stroke_px = match self.stroke_px as i32 {
            0..=3 => 4.0,
            4..=5 => 7.0,
            6..=9 => 12.0,
            _ => 2.5,
        };
    }

    pub fn stroke_label(&self) -> &'static str {
        match self.stroke_px as i32 {
            0..=3 => "S",
            4..=5 => "M",
            6..=9 => "L",
            _ => "XL",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_redo_clear_and_stroke_cycle() {
        let mut st = AnnotateState::new();
        assert!(!st.has_items());
        st.commit(AnnotationItem {
            tool: AnnotationTool::Rect,
            x0: 1.0,
            y0: 2.0,
            x1: 10.0,
            y1: 20.0,
            color: AnnotationColor::Red,
            stroke_px: 4.0,
            text: String::new(),
        });
        assert!(st.has_items());
        assert!(st.undo());
        assert!(!st.has_items());
        assert!(st.redo());
        assert!(st.has_items());
        st.clear();
        assert!(!st.has_items());
        assert!(st.redo_stack.is_empty());

        let s0 = st.stroke_px;
        st.cycle_stroke();
        assert_ne!(st.stroke_px, s0);
    }
}
