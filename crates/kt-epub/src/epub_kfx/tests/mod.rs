mod hw2_code_landmarks;
mod mixed_and_nav;
mod unit_and_parallel;
mod wave2_features;
mod wave2_reflow;
mod wave_hw2;

use kt_ion::{IonValue, SID_VERSION};
use kt_kfx::kfx::{EntityPayload, KfxContainer};

pub(super) fn find_feature_major(container: &KfxContainer, ns: &str, name: &str) -> Option<i64> {
    let ent = container.entities.iter().find(|e| e.ftype == 585)?;
    let EntityPayload::Ion(ion) = &ent.payload else {
        return None;
    };
    for feat in ion.field(590)?.as_list()? {
        if feat.field(586).and_then(IonValue::as_str) == Some(ns)
            && feat.field(492).and_then(IonValue::as_str) == Some(name)
        {
            return feat.field(589)?.field(SID_VERSION)?.field(587)?.as_i64();
        }
    }
    None
}

pub(super) fn has_ion_type(node: &IonValue, target_type: u32) -> bool {
    if node.field(159).and_then(IonValue::as_symbol) == Some(target_type) {
        return true;
    }
    if let Some(children) = node.field(146).and_then(IonValue::as_list) {
        return children.iter().any(|c| has_ion_type(c, target_type));
    }
    false
}
