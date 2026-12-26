/// Plans speculative neighbor prefetch order around the active image index.
///
/// Always stays within `current - 2 ..= current + 4` (clamped to `0..total`),
/// excluding `current` itself and prioritizing the user's scrub direction.
pub struct PrefetchPlanner;

impl PrefetchPlanner {
    pub fn plan(current: usize, total: usize, direction: i32) -> Vec<usize> {
        if total <= 1 || current >= total {
            return Vec::new();
        }
        let offsets: &[isize] = if direction < 0 {
            &[-1, 1, -2, 2, 3, 4]
        } else {
            &[1, -1, 2, 3, -2, 4]
        };

        let mut out = Vec::with_capacity(offsets.len());
        for &offset in offsets {
            let idx = current as isize + offset;
            if idx >= 0 && (idx as usize) < total {
                out.push(idx as usize);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_and_backward_order() {
        assert_eq!(PrefetchPlanner::plan(5, 20, 1), vec![6, 4, 7, 8, 3, 9]);
        assert_eq!(PrefetchPlanner::plan(5, 20, -1), vec![4, 6, 3, 7, 8, 9]);
    }

    #[test]
    fn clamps_to_bounds() {
        assert_eq!(PrefetchPlanner::plan(0, 3, 1), vec![1, 2]);
        assert_eq!(PrefetchPlanner::plan(0, 1, 1), Vec::<usize>::new());
        assert_eq!(PrefetchPlanner::plan(2, 3, -1), vec![1, 0]);
    }
}
