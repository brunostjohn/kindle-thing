use crate::engine::ion::{IonValue, SID_VERSION};

/// Maps a fixed-layout section EID to its corresponding reflowable text section EID
/// for Kindle's Switchable Dual Reading Orders (`$701`/`$702`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchMapping {
    pub fixed_section_eid: i64,
    pub reflow_section_eid: i64,
}

/// Build `$169 reading_orders` containing both `$351 default` (reflowable) and
/// `$701 default_fixed_reading_order` (fixed layout), matching Amazon KFX & `kfxlib`.
pub fn build_dual_reading_orders(
    reflow_section_sids: &[u32],
    fixed_section_sids: &[u32],
) -> IonValue {
    IonValue::List(vec![
        IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (
                170,
                IonValue::List(
                    reflow_section_sids
                        .iter()
                        .copied()
                        .map(IonValue::Symbol)
                        .collect(),
                ),
            ),
        ]),
        IonValue::Struct(vec![
            (178, IonValue::Symbol(701)),
            (
                170,
                IonValue::List(
                    fixed_section_sids
                        .iter()
                        .copied()
                        .map(IonValue::Symbol)
                        .collect(),
                ),
            ),
        ]),
    ])
}

/// Build `$702 reading_order_switch_map` linking fixed-layout sections and reflowable sections
/// bidirectionally via `$703 switch_map`, `$704 target_reading_order`, and `$705 source_position`.
pub fn build_reading_order_switch_map(mappings: &[SwitchMapping]) -> IonValue {
    let mut fixed_to_reflow = Vec::with_capacity(mappings.len());
    let mut reflow_to_fixed = Vec::with_capacity(mappings.len());
    for m in mappings {
        fixed_to_reflow.push(IonValue::Struct(vec![
            (
                705,
                IonValue::Struct(vec![
                    (155, IonValue::Int(m.fixed_section_eid as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
            (
                163,
                IonValue::Struct(vec![
                    (155, IonValue::Int(m.reflow_section_eid as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ]));
        reflow_to_fixed.push(IonValue::Struct(vec![
            (
                705,
                IonValue::Struct(vec![
                    (155, IonValue::Int(m.reflow_section_eid as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
            (
                163,
                IonValue::Struct(vec![
                    (155, IonValue::Int(m.fixed_section_eid as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ]));
    }
    IonValue::List(vec![
        IonValue::Struct(vec![
            (178, IonValue::Symbol(701)),
            (704, IonValue::Symbol(351)),
            (703, IonValue::List(fixed_to_reflow)),
        ]),
        IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (704, IonValue::Symbol(701)),
            (703, IonValue::List(reflow_to_fixed)),
        ]),
    ])
}

/// Official `$585 content_features` entry for switchable dual reading orders.
pub fn dual_reading_order_feature_entry() -> IonValue {
    IonValue::Struct(vec![
        (586, IonValue::String("com.amazon.yjconversion".into())),
        (
            492,
            IonValue::String("multiple_reading_orders-switchable".into()),
        ),
        (
            589,
            IonValue::Struct(vec![(
                SID_VERSION,
                IonValue::Struct(vec![(587, IonValue::Int(1)), (588, IonValue::Int(0))]),
            )]),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_dual_reading_orders_and_bidirectional_switch_map() {
        let orders = build_dual_reading_orders(&[900, 901], &[910, 911]);
        let list = orders.as_list().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].field(178).and_then(IonValue::as_symbol), Some(351));
        assert_eq!(list[1].field(178).and_then(IonValue::as_symbol), Some(701));

        let switch_map = build_reading_order_switch_map(&[
            SwitchMapping {
                fixed_section_eid: 1000,
                reflow_section_eid: 2000,
            },
            SwitchMapping {
                fixed_section_eid: 1010,
                reflow_section_eid: 2010,
            },
        ]);
        let entries = switch_map.as_list().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0].field(704).and_then(IonValue::as_symbol),
            Some(351)
        );
        assert_eq!(
            entries[1].field(704).and_then(IonValue::as_symbol),
            Some(701)
        );
        assert_eq!(
            entries[0]
                .field(703)
                .and_then(IonValue::as_list)
                .map(<[IonValue]>::len),
            Some(2)
        );

        let feat = dual_reading_order_feature_entry();
        assert_eq!(
            feat.field(492).and_then(IonValue::as_str),
            Some("multiple_reading_orders-switchable")
        );
    }
}
