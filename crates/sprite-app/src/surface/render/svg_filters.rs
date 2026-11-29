use resvg::tiny_skia::{IntRect, NonZeroRect, Transform};
use resvg::usvg::{Group, Node, Tree, filter::Kind};

const MAX_UNITS: u64 = 1_048_576;
const MAX_VISITS: usize = 4096;
const MAX_DEPTH: usize = 64;
const MAX_PRIMITIVES: usize = 64;
const MAX_MERGE_INPUTS: usize = 128;
const MAX_REGION_DIMENSION: u32 = 4096;

pub(super) fn admitted(tree: &Tree, transform: Transform, width: u32, height: u32) -> bool {
    if tree.filters().is_empty() {
        return true;
    }
    let Some(max_bbox) =
        IntRect::from_xywh(-2 * width as i32, -2 * height as i32, 5 * width, 5 * height)
    else {
        return false;
    };
    let mut budget = Budget::default();
    budget
        .children(tree.root(), transform, max_bbox, 0, false)
        .is_some()
}

#[derive(Default)]
struct Budget {
    visits: usize,
    primitives: usize,
    merge_inputs: usize,
    units: u64,
}

impl Budget {
    fn visit(&mut self, depth: usize) -> Option<()> {
        self.visits = self.visits.checked_add(1)?;
        (self.visits <= MAX_VISITS && depth <= MAX_DEPTH).then_some(())
    }

    fn children(
        &mut self,
        group: &Group,
        transform: Transform,
        max_bbox: IntRect,
        depth: usize,
        special: bool,
    ) -> Option<()> {
        for node in group.children() {
            self.visit(depth)?;
            match node {
                Node::Group(group) => self.group(group, transform, max_bbox, depth + 1, special)?,
                Node::Text(text) => {
                    self.group(text.flattened(), transform, max_bbox, depth + 1, special)?
                }
                Node::Path(_) | Node::Image(_) => {
                    let mut result = Some(());
                    node.subroots(|root| {
                        if result.is_some() {
                            result = self.special(root, max_bbox, depth + 1);
                        }
                    });
                    result?;
                }
            }
        }
        Some(())
    }

    fn special(&mut self, group: &Group, max_bbox: IntRect, depth: usize) -> Option<()> {
        self.visit(depth)?;
        self.group(group, Transform::identity(), max_bbox, depth + 1, true)
    }

    fn group(
        &mut self,
        group: &Group,
        parent: Transform,
        max_bbox: IntRect,
        depth: usize,
        special: bool,
    ) -> Option<()> {
        if depth > MAX_DEPTH || (special && !group.filters().is_empty()) {
            return None;
        }
        let mut mask = group.mask();
        let mut mask_depth = depth;
        while let Some(current) = mask {
            mask_depth += 1;
            self.special(current.root(), max_bbox, mask_depth)?;
            mask = current.mask();
        }
        let mut clip = group.clip_path();
        let mut clip_depth = depth;
        while let Some(current) = clip {
            clip_depth += 1;
            self.special(current.root(), max_bbox, clip_depth)?;
            clip = current.clip_path();
        }
        if special {
            return self.children(group, parent, max_bbox, depth, true);
        }
        let mut transform = parent.pre_concat(group.transform());
        for filter in group.filters() {
            self.visit(depth)?;
            let region = integer_rect(filter.rect().transform(transform)?)?;
            if region.width() > MAX_REGION_DIMENSION || region.height() > MAX_REGION_DIMENSION {
                return None;
            }
        }
        let mut source_area = 0;
        if group.should_isolate() {
            // Isolated ancestors change the child origin even when they have no filter.
            let bbox = group.layer_bounding_box().transform(transform)?;
            let layer = if group.filters().is_empty() {
                expanded_layer(bbox)?
            } else {
                integer_rect(bbox)?
            };
            let Some(layer) = layer.intersect(&max_bbox) else {
                return Some(());
            };
            source_area = area(layer);
            transform = Transform::from_translate(-layer.x() as f32, -layer.y() as f32)
                .pre_concat(transform);
        }
        for filter in group.filters() {
            let region = integer_rect(filter.rect().transform(transform)?)?;
            if region.width() > MAX_REGION_DIMENSION || region.height() > MAX_REGION_DIMENSION {
                return None;
            }
            let charged_area = source_area.max(area(region));
            for primitive in filter.primitives() {
                self.primitives = self.primitives.checked_add(1)?;
                if self.primitives > MAX_PRIMITIVES {
                    return None;
                }
                primitive_region(primitive.rect().transform(transform)?, region)?;
                // Weights bound this admission model, not literal renderer instruction counts.
                let weight = match primitive.kind() {
                    Kind::Blend(_)
                    | Kind::ColorMatrix(_)
                    | Kind::ComponentTransfer(_)
                    | Kind::Composite(_) => 4,
                    Kind::Flood(_) => 2,
                    Kind::Offset(_) => 3,
                    Kind::GaussianBlur(_) => 12,
                    Kind::DropShadow(_) => 20,
                    Kind::Merge(merge) => {
                        self.merge_inputs = self.merge_inputs.checked_add(merge.inputs().len())?;
                        if self.merge_inputs > MAX_MERGE_INPUTS {
                            return None;
                        }
                        2 + 2 * merge.inputs().len() as u64
                    }
                    _ => return None,
                };
                self.units = self.units.checked_add(charged_area.checked_mul(weight)?)?;
                if self.units > MAX_UNITS {
                    return None;
                }
            }
        }
        self.children(group, transform, max_bbox, depth, false)
    }
}

fn area(rect: IntRect) -> u64 {
    u64::from(rect.width()) * u64::from(rect.height())
}

fn integer_rect(rect: NonZeroRect) -> Option<IntRect> {
    let x = rect.x().floor();
    let y = rect.y().floor();
    let width = rect.width().ceil().max(1.0);
    let height = rect.height().ceil().max(1.0);
    if [x, y, width, height].iter().any(|n| !n.is_finite())
        || x < i32::MIN as f32
        || y < i32::MIN as f32
        || x >= i32::MAX as f32
        || y >= i32::MAX as f32
        || width >= i32::MAX as f32
        || height >= i32::MAX as f32
    {
        return None;
    }
    IntRect::from_xywh(x as i32, y as i32, width as u32, height as u32)
}

fn primitive_region(rect: NonZeroRect, filter_region: IntRect) -> Option<IntRect> {
    let rect = integer_rect(rect)?;
    if rect.width() > MAX_REGION_DIMENSION || rect.height() > MAX_REGION_DIMENSION {
        return None;
    }
    // The renderer converts every primitive region and translates it when clipping results.
    filter_region.x().checked_neg()?;
    filter_region.y().checked_neg()?;
    IntRect::from_xywh(
        rect.x().checked_sub(filter_region.x())?,
        rect.y().checked_sub(filter_region.y())?,
        rect.width(),
        rect.height(),
    )?;
    Some(rect)
}

fn expanded_layer(rect: NonZeroRect) -> Option<IntRect> {
    let rect = integer_rect(rect)?;
    IntRect::from_xywh(
        rect.x().checked_sub(2)?,
        rect.y().checked_sub(2)?,
        rect.width().checked_add(4)?,
        rect.height().checked_add(4)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(body: &str) -> Tree {
        Tree::from_str(
            &format!("<svg xmlns='http://www.w3.org/2000/svg' width='64' height='64'>{body}</svg>"),
            &resvg::usvg::Options::default(),
        )
        .unwrap()
    }

    fn units(body: &str) -> Option<u64> {
        let tree = tree(body);
        let mut budget = Budget::default();
        let bounds = IntRect::from_xywh(-128, -128, 320, 320).unwrap();
        budget.children(tree.root(), Transform::identity(), bounds, 0, false)?;
        Some(budget.units)
    }

    #[test]
    fn primitive_region_conversion_and_relative_clipping_are_checked_without_rasters() {
        let filter = IntRect::from_xywh(0, 0, 16, 16).unwrap();
        for rect in [
            NonZeroRect::from_xywh(3_000_000_000.0, 0.0, 512.0, 1.0).unwrap(),
            NonZeroRect::from_xywh(-3_000_000_000.0, 0.0, 512.0, 1.0).unwrap(),
            NonZeroRect::from_xywh(0.0, 0.0, 4097.0, 1.0).unwrap(),
            NonZeroRect::from_xywh(0.0, 0.0, 1.0, 4097.0).unwrap(),
            NonZeroRect::from_xywh(0.0, 0.0, 3_000_000_000.0, 1.0).unwrap(),
        ] {
            assert!(primitive_region(rect, filter).is_none());
        }
        let rect = NonZeroRect::from_xywh(2_147_483_392.0, 0.0, 128.0, 1.0).unwrap();
        assert!(integer_rect(rect).is_some());
        assert!(primitive_region(rect, IntRect::from_xywh(-512, 0, 16, 16).unwrap()).is_none());
        let rect = NonZeroRect::from_xywh(-2_147_483_648.0, 0.0, 256.0, 1.0).unwrap();
        assert!(primitive_region(rect, IntRect::from_xywh(1, 0, 16, 16).unwrap()).is_none());
        assert!(primitive_region(rect, IntRect::from_xywh(i32::MIN, 0, 16, 16).unwrap()).is_none());
        assert!(
            primitive_region(NonZeroRect::from_xywh(1.0, 1.0, 16.0, 8.0).unwrap(), filter)
                .is_some()
        );
        assert!(
            primitive_region(
                NonZeroRect::from_xywh(0.0, 0.0, 4096.0, 1.0).unwrap(),
                filter
            )
            .is_some()
        );
    }

    #[test]
    fn unequal_filter_regions_charge_the_actual_union_source_layer() {
        let body = "<defs><filter id='a' filterUnits='userSpaceOnUse' x='0' y='0' width='16' height='16'><feColorMatrix/></filter><filter id='b' filterUnits='userSpaceOnUse' x='0' y='0' width='128' height='128'><feFlood/></filter></defs><rect width='16' height='16' filter='url(#a) url(#b)'/>";
        assert_eq!(units(body), Some(128 * 128 * (4 + 2)));
    }

    #[test]
    fn isolated_opacity_ancestor_shifts_nested_clipping_context() {
        let body = "<defs><filter id='a' filterUnits='userSpaceOnUse' x='0' y='0' width='256' height='16'><feFlood/></filter><filter id='b' filterUnits='userSpaceOnUse' x='0' y='0' width='16' height='16'><feColorMatrix/></filter></defs><g opacity='.5'><rect x='100' width='1' height='1'/><g transform='translate(200 0)' filter='url(#a) url(#b)'><rect width='16' height='16'/></g></g>";
        // Parent layer starts at 98, so the child's clipped source is 90 x 16.
        assert_eq!(units(body), Some(256 * 16 * 2 + 90 * 16 * 4));
    }

    #[test]
    fn transformed_unclipped_regions_are_charged_and_dimension_checked() {
        let defs = "<defs><filter id='a' filterUnits='userSpaceOnUse' x='0' y='0' width='16' height='16'><feFlood/></filter></defs>";
        assert_eq!(
            units(&format!(
                "{defs}<g transform='scale(2 3)' filter='url(#a)'><rect width='16' height='16'/></g>"
            )),
            Some(32 * 48 * 2)
        );
        assert_eq!(
            units(&format!(
                "{defs}<g transform='scale(257)' filter='url(#a)'><rect width='16' height='16'/></g>"
            )),
            None
        );
        assert_eq!(
            units(
                "<defs><filter id='a' filterUnits='userSpaceOnUse' x='-100' y='-100' width='512' height='512'><feFlood/></filter></defs><rect width='16' height='16' filter='url(#a)'/>"
            ),
            Some(512 * 512 * 2)
        );
    }

    #[test]
    fn reused_definitions_charge_each_use_and_exact_threshold() {
        let defs = "<defs><filter id='a' filterUnits='userSpaceOnUse' x='0' y='0' width='512' height='512'><feFlood/></filter></defs>";
        let use_filter = "<rect width='16' height='16' filter='url(#a)'/>";
        assert_eq!(
            units(&format!("{defs}{}", use_filter.repeat(2))),
            Some(MAX_UNITS)
        );
        assert_eq!(units(&format!("{defs}{}", use_filter.repeat(3))), None);
    }

    #[test]
    fn primitive_merge_visit_and_depth_limits_are_independent() {
        let filter = |body: String| {
            format!(
                "<defs><filter id='a' x='0' y='0' width='1' height='1'>{body}</filter></defs><rect width='1' height='1' filter='url(#a)'/>"
            )
        };
        assert!(units(&filter("<feFlood/>".repeat(64))).is_some());
        assert!(units(&filter("<feFlood/>".repeat(65))).is_none());
        assert!(
            units(&filter(format!(
                "<feMerge>{}</feMerge>",
                "<feMergeNode in='SourceGraphic'/>".repeat(128)
            )))
            .is_some()
        );
        assert!(
            units(&filter(format!(
                "<feMerge>{}</feMerge>",
                "<feMergeNode in='SourceGraphic'/>".repeat(129)
            )))
            .is_none()
        );
        let small = filter("<feFlood/>".to_owned());
        assert!(
            units(&format!(
                "{small}{}",
                "<rect width='1' height='1'/>".repeat(MAX_VISITS)
            ))
            .is_none()
        );
        assert!(
            units(&format!(
                "{}{}{}",
                "<g opacity='.5'>".repeat(65),
                small,
                "</g>".repeat(65)
            ))
            .is_none()
        );
    }
}
