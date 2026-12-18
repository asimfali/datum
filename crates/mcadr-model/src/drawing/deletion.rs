//! The exact dependency list shown to the user and checked again before deletion.

use std::collections::{BTreeMap, BTreeSet};

use super::{DimensionView, DrawingAnnotation, DrawingPage, DrawingView};

#[derive(Clone, Debug, serde::Serialize, schemars::JsonSchema)]
pub struct ViewDeletion {
    pub sheet: String,
    /// The selected view first, then its descendants in breadth-first order.
    pub views: Vec<DrawingView>,
    pub dimensions: Vec<DrawingAnnotation>,
}

/// The root and all linked descendants, including views detached on paper.
pub(super) fn view_branch(all: &[DrawingView], view: DimensionView) -> Option<Vec<DrawingView>> {
    let root = all.iter().find(|v| v.key() == view)?;
    let mut children = BTreeMap::<_, Vec<_>>::new();
    for v in all {
        if let Some(parent) = v.parent {
            children.entry(parent).or_default().push(v);
        }
    }
    let mut views = vec![root.clone()];
    let mut index = 0;
    while index < views.len() {
        if let Some(descendants) = children.remove(&views[index].key()) {
            views.extend(descendants.into_iter().cloned());
        }
        index += 1;
    }
    Some(views)
}

impl DrawingPage {
    pub fn view_deletion(&self, view: DimensionView) -> Option<ViewDeletion> {
        let views = view_branch(&self.views, view)?;
        let keys: BTreeSet<_> = views.iter().map(|v| v.key()).collect();
        let dimensions = self.dimensions.annotations.iter().filter(|d| keys.contains(&d.view())).cloned().collect();
        Some(ViewDeletion { sheet: self.name.clone(), views, dimensions })
    }

    /// Exclude the old dimension from the chain check for its replacement.
    pub(crate) fn take_lost_dimension(&mut self, previous: &DrawingAnnotation) -> Result<usize, String> {
        if self.dimension_resolves(previous) {
            return Err("the previous dimension still resolves".into());
        }
        let expected = serde_json::json!(previous);
        let annotations = &mut self.dimensions.annotations;
        let index = annotations
            .iter()
            .position(|d| d.view() == previous.view() && d.placement() == previous.placement() && serde_json::json!(d) == expected)
            .ok_or("the missing dimension has changed")?;
        annotations.remove(index);
        Ok(index)
    }
}
