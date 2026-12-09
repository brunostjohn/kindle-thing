use super::{
    KvgPath, KvgShape, PathBundleBuilder,
    svg_color::{IDENTITY, mul_matrix},
    svg_compile::SvgPaintState,
    svg_gradient::{
        GradCoord, SvgGradient, SvgGradientKind, apply_matrix_pt, sample_gradient_stops,
    },
    svg_poly::{clip_polygon_half_plane, polygons_bbox},
};

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_gradient_fill_shapes(
    grad: &SvgGradient,
    orig_path: &KvgPath,
    polygons: &[Vec<(f64, f64)>],
    st: &SvgPaintState,
    view_box: (f64, f64, f64, f64),
    bundle: &mut PathBundleBuilder,
    shapes: &mut Vec<KvgShape>,
) -> bool {
    if grad.stops.is_empty() {
        return false;
    }
    let eff_opacity = (st.opacity * st.fill_opacity).clamp(0.0, 1.0);
    let make_fill_shape = |path_index: usize, transform: [f64; 6], argb: u32| -> KvgShape {
        let stop_a = ((argb >> 24) & 0xFF) as f64 / 255.0;
        let total_op = (eff_opacity * stop_a).clamp(0.0, 1.0);
        KvgShape {
            path_index,
            transform,
            fill_color: Some(0xFF00_0000 | (argb & 0x00FF_FFFF)),
            fill_opacity: (total_op < 0.999).then_some(total_op),
            fill_rule_evenodd: st.fill_evenodd,
            stroke_color: None,
            stroke_width: 0.0,
        }
    };

    // Single-stop gradient reduces cleanly to one solid filled shape.
    if grad.stops.len() == 1 {
        let idx = bundle.push_path(orig_path.clone());
        shapes.push(make_fill_shape(idx, st.transform, grad.stops[0].color));
        return true;
    }

    let Some((min_x, min_y, max_x, max_y)) = polygons_bbox(polygons) else {
        return false;
    };
    let bw = (max_x - min_x).max(1e-6);
    let bh = (max_y - min_y).max(1e-6);
    let (vb_x, vb_y, vb_w, vb_h) = view_box;
    let user_space = grad.user_space.unwrap_or(false);
    let grad_mat = grad.gradient_transform.unwrap_or(IDENTITY);

    match grad.kind {
        SvgGradientKind::Linear { x1, y1, x2, y2 } => {
            let c_x1 = x1.unwrap_or(GradCoord {
                value: 0.0,
                is_percent: true,
            });
            let c_y1 = y1.unwrap_or(GradCoord {
                value: 0.0,
                is_percent: true,
            });
            let c_x2 = x2.unwrap_or(GradCoord {
                value: 100.0,
                is_percent: true,
            });
            let c_y2 = y2.unwrap_or(GradCoord {
                value: 0.0,
                is_percent: true,
            });

            let (gx1, gy1, gx2, gy2) = if user_space {
                let p1 = apply_matrix_pt(
                    grad_mat,
                    c_x1.resolve_user(vb_x, vb_w),
                    c_y1.resolve_user(vb_y, vb_h),
                );
                let p2 = apply_matrix_pt(
                    grad_mat,
                    c_x2.resolve_user(vb_x, vb_w),
                    c_y2.resolve_user(vb_y, vb_h),
                );
                (p1.0, p1.1, p2.0, p2.1)
            } else {
                let bbox_mat = [bw, 0.0, 0.0, bh, min_x, min_y];
                let eff_mat = mul_matrix(bbox_mat, grad_mat);
                let p1 = apply_matrix_pt(eff_mat, c_x1.resolve_bbox(), c_y1.resolve_bbox());
                let p2 = apply_matrix_pt(eff_mat, c_x2.resolve_bbox(), c_y2.resolve_bbox());
                (p1.0, p1.1, p2.0, p2.1)
            };

            let dx = gx2 - gx1;
            let dy = gy2 - gy1;
            let len_sq = dx * dx + dy * dy;
            if len_sq < 1e-9 {
                let idx = bundle.push_path(orig_path.clone());
                let col = grad.stops[grad.stops.len() - 1].color;
                shapes.push(make_fill_shape(idx, st.transform, col));
                return true;
            }

            let nx = dx / len_sq;
            let ny = dy / len_sq;
            let base = -(gx1 * dx + gy1 * dy) / len_sq;

            let mut t_min = f64::INFINITY;
            let mut t_max = f64::NEG_INFINITY;
            for poly in polygons {
                for &(px, py) in poly {
                    let t = nx * px + ny * py + base;
                    t_min = t_min.min(t);
                    t_max = t_max.max(t);
                }
            }
            if !t_min.is_finite() || !t_max.is_finite() || (t_max - t_min) < 1e-9 {
                let idx = bundle.push_path(orig_path.clone());
                let col = sample_gradient_stops(&grad.stops, 0.5);
                shapes.push(make_fill_shape(idx, st.transform, col));
                return true;
            }

            // Build sorted strip boundaries: pad region (< 0), 32 smooth strips over [0, 1]
            // (preserving exact intermediate stop offsets), and pad region (> 1).
            const LINEAR_STRIPS: usize = 32;
            let mut cuts: Vec<f64> = Vec::with_capacity(LINEAR_STRIPS + grad.stops.len() + 4);
            cuts.push(t_min);
            let span_lo = t_min.max(0.0);
            let span_hi = t_max.min(1.0);
            if span_hi > span_lo + 1e-6 {
                for k in 0..=LINEAR_STRIPS {
                    let t = span_lo + (span_hi - span_lo) * (k as f64 / LINEAR_STRIPS as f64);
                    cuts.push(t);
                }
                for stop in &grad.stops {
                    if stop.offset > span_lo + 1e-4 && stop.offset < span_hi - 1e-4 {
                        cuts.push(stop.offset);
                    }
                }
            }
            cuts.push(t_max);
            cuts.sort_by(f64::total_cmp);

            // Deduplicate nearly-coincident cut values
            let mut merged: Vec<f64> = Vec::with_capacity(cuts.len());
            for c in cuts {
                if let Some(&prev) = merged.last()
                    && (c - prev).abs() < 1e-4
                {
                    continue;
                }
                merged.push(c);
            }
            if merged.len() < 2 {
                let idx = bundle.push_path(orig_path.clone());
                let col = sample_gradient_stops(&grad.stops, 0.5 * (t_min + t_max));
                shapes.push(make_fill_shape(idx, st.transform, col));
                return true;
            }

            let grad_len = len_sq.sqrt();
            let seam_overlap_base = 0.5 / grad_len;
            let num_bands = merged.len() - 1;
            let mut emitted = 0usize;

            for k in 0..num_bands {
                let t0 = merged[k];
                let t1 = merged[k + 1];
                let t_mid = 0.5 * (t0 + t1);
                let argb = sample_gradient_stops(&grad.stops, t_mid);
                let stop_a = ((argb >> 24) & 0xFF) as f64 / 255.0;
                let total_op = (eff_opacity * stop_a).clamp(0.0, 1.0);

                // Overlap opaque strip seams by ~0.5px so rasterizers never show hairline gaps.
                let overlap = if total_op >= 0.999 && k + 1 < num_bands {
                    seam_overlap_base.min((t1 - t0) * 0.45)
                } else {
                    0.0
                };
                let lo = if k == 0 { t0 - 1e-4 } else { t0 };
                let hi = if k + 1 == num_bands {
                    t1 + 1e-4
                } else {
                    t1 + overlap
                };

                let mut strip_path = KvgPath::default();
                for poly in polygons {
                    let c1 = clip_polygon_half_plane(poly, nx, ny, base - lo);
                    if c1.len() < 3 {
                        continue;
                    }
                    let c2 = clip_polygon_half_plane(&c1, -nx, -ny, hi - base);
                    if c2.len() < 3 {
                        continue;
                    }
                    strip_path.move_to(c2[0].0, c2[0].1);
                    for &(px, py) in &c2[1..] {
                        strip_path.line_to(px, py);
                    }
                    strip_path.close();
                }
                if !strip_path.is_empty() {
                    let idx = bundle.push_path(strip_path);
                    shapes.push(make_fill_shape(idx, st.transform, argb));
                    emitted += 1;
                }
            }
            emitted > 0
        }
        SvgGradientKind::Radial { cx, cy, r, fx, fy } => {
            let c_cx = cx.unwrap_or(GradCoord {
                value: 50.0,
                is_percent: true,
            });
            let c_cy = cy.unwrap_or(GradCoord {
                value: 50.0,
                is_percent: true,
            });
            let c_r = r.unwrap_or(GradCoord {
                value: 50.0,
                is_percent: true,
            });
            let c_fx = fx.unwrap_or(c_cx);
            let c_fy = fy.unwrap_or(c_cy);

            let (rcx, rcy, rfx, rfy, r_norm) = if user_space {
                let p_c = apply_matrix_pt(
                    grad_mat,
                    c_cx.resolve_user(vb_x, vb_w),
                    c_cy.resolve_user(vb_y, vb_h),
                );
                let p_f = apply_matrix_pt(
                    grad_mat,
                    c_fx.resolve_user(vb_x, vb_w),
                    c_fy.resolve_user(vb_y, vb_h),
                );
                let r_val = c_r.resolve_user(0.0, ((vb_w * vb_w + vb_h * vb_h) * 0.5).sqrt());
                let shape_r = (bw.max(bh) * 0.5).max(1e-6);
                (
                    p_c.0.clamp(min_x, max_x),
                    p_c.1.clamp(min_y, max_y),
                    p_f.0.clamp(min_x, max_x),
                    p_f.1.clamp(min_y, max_y),
                    (r_val / shape_r).clamp(0.1, 4.0),
                )
            } else {
                let bbox_mat = [bw, 0.0, 0.0, bh, min_x, min_y];
                let eff_mat = mul_matrix(bbox_mat, grad_mat);
                let p_c = apply_matrix_pt(eff_mat, c_cx.resolve_bbox(), c_cy.resolve_bbox());
                let p_f = apply_matrix_pt(eff_mat, c_fx.resolve_bbox(), c_fy.resolve_bbox());
                (
                    p_c.0.clamp(min_x, max_x),
                    p_c.1.clamp(min_y, max_y),
                    p_f.0.clamp(min_x, max_x),
                    p_f.1.clamp(min_y, max_y),
                    (c_r.resolve_bbox() * 2.0).clamp(0.1, 4.0),
                )
            };

            // Emit 20 concentric scaled copies from outer (t=1.0) to inner (t=0.0)
            // reusing ONE single canonical path in `bundle`!
            const RADIAL_RINGS: usize = 20;
            let idx = bundle.push_path(orig_path.clone());
            for k in (0..RADIAL_RINGS).rev() {
                let frac = (k + 1) as f64 / RADIAL_RINGS as f64;
                let t_sample = if k + 1 == RADIAL_RINGS {
                    1.0
                } else if k == 0 {
                    0.0
                } else {
                    (k as f64 / (RADIAL_RINGS - 1) as f64 / r_norm).clamp(0.0, 1.0)
                };
                let argb = sample_gradient_stops(&grad.stops, t_sample);
                let cx_k = rfx + (rcx - rfx) * frac;
                let cy_k = rfy + (rcy - rfy) * frac;
                let local_mat = [frac, 0.0, 0.0, frac, cx_k - frac * rcx, cy_k - frac * rcy];
                let tr = mul_matrix(st.transform, local_mat);
                shapes.push(make_fill_shape(idx, tr, argb));
            }
            true
        }
    }
}
