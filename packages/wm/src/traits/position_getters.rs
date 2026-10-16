use ambassador::delegatable_trait;
use wm_platform::Rect;

#[delegatable_trait]
pub trait PositionGetters {
  fn to_rect(&self) -> anyhow::Result<Rect>;
}

/// Implements the `PositionGetters` trait for tiling containers that can
/// be resized. This is used by `SplitContainer` and `TilingWindow`.
///
/// Expects that the struct has a wrapping `RefCell` containing a struct
/// with an `id` and a `parent` field.
#[macro_export]
macro_rules! impl_position_getters_as_resizable {
  ($struct_name:ident) => {
    impl PositionGetters for $struct_name {
      fn to_rect(&self) -> anyhow::Result<Rect> {
        let parent = self
          .parent()
          .and_then(|parent| parent.as_direction_container().ok())
          .context("Parent does not have a tiling direction.")?;

        let parent_rect = parent.to_rect()?;

        let (horizontal_gap, vertical_gap) = self.inner_gaps()?;
        let tiling_direction = parent.tiling_direction();
        let inner_gap = match tiling_direction {
          TilingDirection::Vertical => vertical_gap,
          TilingDirection::Horizontal => horizontal_gap,
        };

        // Single pass over the parent's children: count tiling children
        // and accumulate the sizes of previous tiling siblings. This
        // avoids the previous O(n^2) behavior from `tiling_siblings()`
        // + recursive `sibling.to_rect()` calls.
        let self_id = self.id();
        let self_size = self.tiling_size();
        let (tiling_count, prev_count, prev_size_sum) = {
          let parent_container: crate::models::Container =
            parent.clone().into();
          let children = parent_container.borrow_children();
          let mut tiling_count = 0usize;
          let mut prev_count = 0usize;
          let mut prev_size_sum = 0.0f32;
          let mut found_self = false;

          for child in children.iter() {
            let Ok(tiling_child) =
              child.as_tiling_container()
            else {
              // Non-tiling children don't affect tiling layout, but the
              // target container itself is always tiling, so `found_self`
              // tracking stays correct even with interleaved children.
              if child.id() == self_id {
                found_self = true;
              }
              continue;
            };

            tiling_count += 1;

            if tiling_child.id() == self_id {
              found_self = true;
            } else if !found_self {
              prev_count += 1;
              prev_size_sum += tiling_child.tiling_size();
            }
          }

          (tiling_count, prev_count, prev_size_sum)
        };

        // Number of gaps between tiling children.
        let gap_count = tiling_count.saturating_sub(1) as i32;

        #[allow(
          clippy::cast_precision_loss,
          clippy::cast_possible_truncation,
          clippy::cast_possible_wrap
        )]
        let (width, height, x, y) = match tiling_direction {
          TilingDirection::Vertical => {
            let available_height =
              parent_rect.height() - inner_gap * gap_count;
            let height = (self_size * available_height as f32) as i32;
            let offset_y = (prev_size_sum * available_height as f32) as i32
              + inner_gap * prev_count as i32;
            (
              parent_rect.width(),
              height,
              parent_rect.x(),
              parent_rect.y() + offset_y,
            )
          }
          TilingDirection::Horizontal => {
            let available_width =
              parent_rect.width() - inner_gap * gap_count;
            let width =
              (available_width as f32 * self_size).round() as i32;
            let offset_x = (prev_size_sum * available_width as f32).round()
              as i32
              + inner_gap * prev_count as i32;
            (
              width,
              parent_rect.height(),
              parent_rect.x() + offset_x,
              parent_rect.y(),
            )
          }
        };

        Ok(Rect::from_xy(x, y, width, height))
      }
    }
  };
}
