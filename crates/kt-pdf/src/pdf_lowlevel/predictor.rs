use anyhow::{Context, Result, bail};

#[inline]
pub(crate) fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a = a as i32;
    let b = b as i32;
    let c = c as i32;
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

/// Reverse PDF `/DecodeParms` TIFF Predictor 2 or PNG Predictors 10..=15 in-place
/// with filter branches hoisted outside the inner row loop for SIMD auto-vectorization.
pub(crate) fn apply_pdf_predictor_in_place(
    data: &mut Vec<u8>,
    predictor: u32,
    columns: usize,
    colors: usize,
    bpc: usize,
) -> Result<()> {
    if predictor <= 1 {
        return Ok(());
    }
    if !(1..=8).contains(&colors) || !matches!(bpc, 1 | 2 | 4 | 8 | 16) || columns == 0 {
        bail!("Invalid PDF predictor parameters");
    }
    let bits_per_pixel = colors
        .checked_mul(bpc)
        .context("PDF predictor bits_per_pixel overflow")?;
    let row_bits = columns
        .checked_mul(bits_per_pixel)
        .context("PDF predictor row_bits overflow")?;
    let row_bytes = row_bits.div_ceil(8);
    if row_bytes == 0 {
        bail!("PDF predictor row_bytes is zero");
    }

    if (10..=15).contains(&predictor) {
        let bpp = bits_per_pixel.div_ceil(8).max(1);
        let stride = row_bytes
            .checked_add(1)
            .context("PDF PNG predictor stride overflow")?;
        let num_rows = data.len() / stride;
        let total_out = num_rows
            .checked_mul(row_bytes)
            .context("PDF PNG predictor total_out overflow")?;

        for row_idx in 0..num_rows {
            let src_base = row_idx * stride;
            let filter = data[src_base];
            let src_payload = src_base + 1;
            let dst_base = row_idx * row_bytes;
            // `src_payload = dst_base + row_idx + 1 > dst_base` and
            // `dst_base + row_bytes < (row_idx + 1) * stride`, so shifting the row payload
            // down into `dst_base` never overlaps previously decoded rows or unread future rows.
            data.copy_within(src_payload..src_payload + row_bytes, dst_base);

            match filter {
                0 => {
                    // PNG None: already in place.
                }
                1 => {
                    // PNG Sub: cur[x] += cur[x - bpp]
                    let cur = &mut data[dst_base..dst_base + row_bytes];
                    for x in bpp..row_bytes {
                        cur[x] = cur[x].wrapping_add(cur[x - bpp]);
                    }
                }
                2 => {
                    // PNG Up: cur[x] += prev[x] (auto-vectorizes to SIMD byte add)
                    if row_idx > 0 {
                        let (before, after) = data.split_at_mut(dst_base);
                        let prev = &before[dst_base - row_bytes..dst_base];
                        let cur = &mut after[..row_bytes];
                        for (c, &p) in cur.iter_mut().zip(prev.iter()) {
                            *c = c.wrapping_add(p);
                        }
                    }
                }
                3 => {
                    // PNG Average: cur[x] += ((left + up) >> 1)
                    if row_idx == 0 {
                        let cur = &mut data[dst_base..dst_base + row_bytes];
                        for x in bpp..row_bytes {
                            cur[x] = cur[x].wrapping_add(cur[x - bpp] >> 1);
                        }
                    } else {
                        let (before, after) = data.split_at_mut(dst_base);
                        let prev = &before[dst_base - row_bytes..dst_base];
                        let cur = &mut after[..row_bytes];
                        let first_end = bpp.min(row_bytes);
                        for x in 0..first_end {
                            cur[x] = cur[x].wrapping_add(prev[x] >> 1);
                        }
                        for x in first_end..row_bytes {
                            let avg = ((u16::from(cur[x - bpp]) + u16::from(prev[x])) >> 1) as u8;
                            cur[x] = cur[x].wrapping_add(avg);
                        }
                    }
                }
                4 => {
                    // PNG Paeth: cur[x] += paeth(left, up, up_left)
                    if row_idx == 0 {
                        // When up == 0 and up_left == 0, paeth(left, 0, 0) == left.
                        let cur = &mut data[dst_base..dst_base + row_bytes];
                        for x in bpp..row_bytes {
                            cur[x] = cur[x].wrapping_add(cur[x - bpp]);
                        }
                    } else {
                        let (before, after) = data.split_at_mut(dst_base);
                        let prev = &before[dst_base - row_bytes..dst_base];
                        let cur = &mut after[..row_bytes];
                        let first_end = bpp.min(row_bytes);
                        // When left == 0 and up_left == 0, paeth(0, up, 0) == up.
                        for x in 0..first_end {
                            cur[x] = cur[x].wrapping_add(prev[x]);
                        }
                        for x in first_end..row_bytes {
                            let pred = paeth_predictor(cur[x - bpp], prev[x], prev[x - bpp]);
                            cur[x] = cur[x].wrapping_add(pred);
                        }
                    }
                }
                _ => {
                    // Unknown PNG filter byte: preserve copied bytes.
                }
            }
        }
        data.truncate(total_out);
        return Ok(());
    }

    if predictor == 2 {
        let num_rows = data.len() / row_bytes;
        let total_out = num_rows
            .checked_mul(row_bytes)
            .context("PDF TIFF predictor total_out overflow")?;
        data.truncate(total_out);
        match bpc {
            8 => {
                for row in data.chunks_exact_mut(row_bytes) {
                    for x in colors..row_bytes {
                        row[x] = row[x].wrapping_add(row[x - colors]);
                    }
                }
            }
            16 => {
                let step = colors
                    .checked_mul(2)
                    .context("PDF TIFF predictor 16-bpc step overflow")?;
                for row in data.chunks_exact_mut(row_bytes) {
                    let mut x = step;
                    while x + 1 < row_bytes {
                        let prev_val = u16::from_be_bytes([row[x - step], row[x - step + 1]]);
                        let cur_val = u16::from_be_bytes([row[x], row[x + 1]]);
                        let sum = cur_val.wrapping_add(prev_val).to_be_bytes();
                        row[x] = sum[0];
                        row[x + 1] = sum[1];
                        x += 2;
                    }
                }
            }
            1 | 2 | 4 => {
                let samples_per_byte = 8 / bpc;
                let mask = ((1u16 << bpc) - 1) as u8;
                let total_samples = columns
                    .checked_mul(colors)
                    .context("PDF TIFF predictor total_samples overflow")?;
                let mut samples = vec![0u8; total_samples];
                for row in data.chunks_exact_mut(row_bytes) {
                    for (idx, slot) in samples.iter_mut().enumerate() {
                        let byte = row[idx / samples_per_byte];
                        let shift = 8 - bpc - (idx % samples_per_byte) * bpc;
                        *slot = (byte >> shift) & mask;
                    }
                    for idx in colors..total_samples {
                        samples[idx] = samples[idx].wrapping_add(samples[idx - colors]) & mask;
                    }
                    row.fill(0);
                    for (idx, &val) in samples.iter().enumerate() {
                        let shift = 8 - bpc - (idx % samples_per_byte) * bpc;
                        row[idx / samples_per_byte] |= (val & mask) << shift;
                    }
                }
            }
            _ => bail!("Unsupported bpc {bpc} for TIFF predictor 2"),
        }
        return Ok(());
    }

    bail!("Unsupported PDF predictor {predictor}")
}

/// Reverse PDF `/DecodeParms` TIFF Predictor 2 or PNG Predictors 10..=15 (allocating copy variant).
#[cfg(test)]
pub(crate) fn apply_pdf_predictor(
    data: &[u8],
    predictor: i64,
    colors: usize,
    bpc: usize,
    columns: usize,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if predictor <= 1 {
        return (data.len() <= max_bytes).then(|| data.to_vec());
    }
    let pred_u32 = u32::try_from(predictor).ok()?;
    if !(1..=8).contains(&colors) || !matches!(bpc, 1 | 2 | 4 | 8 | 16) || columns == 0 {
        return None;
    }
    let bits_per_pixel = colors.checked_mul(bpc)?;
    let row_bits = columns.checked_mul(bits_per_pixel)?;
    let row_bytes = row_bits.div_ceil(8);
    if row_bytes == 0 || row_bytes > max_bytes {
        return None;
    }
    let total_out = if (10..=15).contains(&pred_u32) {
        let stride = row_bytes.checked_add(1)?;
        (data.len() / stride).checked_mul(row_bytes)?
    } else if pred_u32 == 2 {
        (data.len() / row_bytes).checked_mul(row_bytes)?
    } else {
        return None;
    };
    if total_out > max_bytes {
        return None;
    }
    let mut buf = data.to_vec();
    apply_pdf_predictor_in_place(&mut buf, pred_u32, columns, colors, bpc).ok()?;
    (buf.len() <= max_bytes).then_some(buf)
}
