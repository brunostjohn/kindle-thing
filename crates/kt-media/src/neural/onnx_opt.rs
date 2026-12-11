//! Pure-Rust, zero-dependency ONNX graph optimizer for Waifu2x CUNet super-resolution models.
//!
//! PyTorch's ONNX export of `nagadomi/nunif` Waifu2x CUNet emits two dynamic graph artifacts that
//! force CoreML EP (and DirectML) to split the 26-conv network into 5 separate subgraphs with
//! hundreds of megabytes of GPU/ANE <-> CPU tensor copies per tile:
//! 1. **SEBlock `Shape/Gather/.../Expand`**: expands `[N, C, 1, 1]` sigmoid weights to `[N, C, H, W]`
//!    before `Mul`, even though ONNX/CoreML `Mul` broadcasts `[N, C, 1, 1]` natively.
//! 2. **Negative-pad skip crops**: lowers `F.pad(x, [-c, -c, -c, -c])` through a 15-node dynamic
//!    `ConstantOfShape -> Concat -> Reshape -> Slice -> Transpose -> Reshape -> Cast -> Pad` chain,
//!    which CoreML rejects and executes on CPU (copying up to 165 MB per skip connection).
//!
//! This module rewrites the loaded ONNX protobuf bytes in memory:
//! - Bypasses all SEBlock `Expand` nodes so `Mul` consumes `Sigmoid` directly (bit-exact).
//! - Replaces all negative-pad chains with native ONNX `Slice` ops (bit-exact).
//! - Eliminates all ~180 dead dynamic shape/pad nodes and unused initializers.
//! - Optionally converts weights, constants, and activations to IEEE 754 `FLOAT16` so Apple
//!   Silicon CoreML MLProgram (ANE + Metal GPU) and DirectML run the entire model as a single
//!   fused FP16 graph with zero CPU fallbacks.

use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet, VecDeque};

const WIRE_VARINT: u8 = 0;
const WIRE_64BIT: u8 = 1;
const WIRE_LEN: u8 = 2;
const WIRE_32BIT: u8 = 5;

const ONNX_FLOAT: u64 = 1;
const ONNX_INT64: u64 = 7;
const ONNX_FLOAT16: u64 = 10;

/// Options controlling in-memory ONNX graph optimization.
#[derive(Clone, Copy, Debug)]
pub(super) struct OnnxOptOptions {
    /// Convert weights, constants, and activations from FP32 to IEEE 754 FP16.
    pub to_fp16: bool,
    /// When `to_fp16` is true: if `true`, graph input/output tensors are FP16 directly;
    /// if `false`, graph I/O remains FP32 with a single `Cast` at entry and exit.
    pub fp16_io: bool,
    /// Optional static input shape `[N, 3, H, W]` to stamp directly onto input `ValueInfo`.
    pub static_input_shape: Option<[i64; 4]>,
    /// Optional static output shape `[N, 3, H_out, W_out]` to stamp onto output `ValueInfo`.
    /// When `None` and `static_input_shape` is `Some([n, c, h, w])`, defaults to Waifu2x CUNet's
    /// `[n, c, (h - 36) * 2, (w - 36) * 2]`.
    pub static_output_shape: Option<[i64; 4]>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(super) struct OnnxOptStats {
    pub orig_nodes: usize,
    pub opt_nodes: usize,
    pub seblocks_collapsed: usize,
    pub neg_pads_replaced: usize,
    pub fp16_converted: bool,
}

#[derive(Clone)]
struct RawField {
    num: u32,
    wire: u8,
    data: FieldData,
}

#[derive(Clone)]
enum FieldData {
    Varint(u64),
    Fixed64([u8; 8]),
    Bytes(Vec<u8>),
    Fixed32([u8; 4]),
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        val |= u64::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            return Ok(val);
        }
        shift += 7;
        if shift >= 64 {
            bail!("Invalid protobuf varint");
        }
    }
    bail!("Unexpected EOF reading protobuf varint");
}

fn write_varint(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn parse_fields(buf: &[u8]) -> Result<Vec<RawField>> {
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let num = (tag >> 3) as u32;
        let wire = (tag & 7) as u8;
        let data = match wire {
            WIRE_VARINT => FieldData::Varint(read_varint(buf, &mut pos)?),
            WIRE_64BIT => {
                if pos + 8 > buf.len() {
                    bail!("Truncated protobuf fixed64");
                }
                let arr: [u8; 8] = buf[pos..pos + 8].try_into().unwrap();
                pos += 8;
                FieldData::Fixed64(arr)
            }
            WIRE_LEN => {
                let len = read_varint(buf, &mut pos)? as usize;
                if pos.checked_add(len).is_none_or(|e| e > buf.len()) {
                    bail!("Truncated protobuf length-delimited field");
                }
                let bytes = buf[pos..pos + len].to_vec();
                pos += len;
                FieldData::Bytes(bytes)
            }
            WIRE_32BIT => {
                if pos + 4 > buf.len() {
                    bail!("Truncated protobuf fixed32");
                }
                let arr: [u8; 4] = buf[pos..pos + 4].try_into().unwrap();
                pos += 4;
                FieldData::Fixed32(arr)
            }
            _ => bail!("Unsupported protobuf wire type {wire}"),
        };
        out.push(RawField { num, wire, data });
    }
    Ok(out)
}

fn encode_fields(fields: &[RawField]) -> Vec<u8> {
    let mut out = Vec::new();
    for f in fields {
        let tag = (u64::from(f.num) << 3) | u64::from(f.wire);
        write_varint(tag, &mut out);
        match &f.data {
            FieldData::Varint(v) => write_varint(*v, &mut out),
            FieldData::Fixed64(b) => out.extend_from_slice(b),
            FieldData::Bytes(b) => {
                write_varint(b.len() as u64, &mut out);
                out.extend_from_slice(b);
            }
            FieldData::Fixed32(b) => out.extend_from_slice(b),
        }
    }
    out
}

fn field_bytes(num: u32, bytes: Vec<u8>) -> RawField {
    RawField {
        num,
        wire: WIRE_LEN,
        data: FieldData::Bytes(bytes),
    }
}

fn field_str(num: u32, s: &str) -> RawField {
    field_bytes(num, s.as_bytes().to_vec())
}

fn field_varint(num: u32, v: u64) -> RawField {
    RawField {
        num,
        wire: WIRE_VARINT,
        data: FieldData::Varint(v),
    }
}

/// Convert IEEE 754 `f32` to `f16` bits (round-to-nearest-even, clamping finite overflows to ±65504).
#[inline]
pub(super) fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;

    if exp == 0xFF {
        if mant == 0 {
            return sign | 0x7C00; // Inf
        }
        return sign | 0x7E00 | ((mant >> 13) as u16); // NaN
    }

    let unbiased = exp - 127;
    if unbiased > 15 {
        return sign | 0x7BFF; // Clamp finite overflow to max finite f16 (65504.0)
    }
    if unbiased < -24 {
        return sign; // Underflow to signed zero
    }
    if unbiased < -14 {
        // Subnormal f16
        let full_mant = mant | 0x0080_0000;
        let shift = (-14 - unbiased) as u32 + 13;
        let half_lsb = 1u32 << (shift - 1);
        let rem = full_mant & ((1u32 << shift) - 1);
        let mut sub = full_mant >> shift;
        if rem > half_lsb || (rem == half_lsb && (sub & 1) != 0) {
            sub += 1;
        }
        return sign | (sub as u16);
    }

    let h_exp = ((unbiased + 15) as u32) << 10;
    let rem = mant & 0x1FFF;
    let mut h_mant = mant >> 13;
    if rem > 0x1000 || (rem == 0x1000 && (h_mant & 1) != 0) {
        h_mant += 1;
    }
    let combined = h_exp + h_mant;
    if combined >= 0x7C00 {
        return sign | 0x7BFF;
    }
    sign | (combined as u16)
}

#[derive(Clone)]
struct OnnxNode {
    inputs: Vec<String>,
    outputs: Vec<String>,
    name: String,
    op_type: String,
    other_fields: Vec<RawField>,
}

impl OnnxNode {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let fields = parse_fields(bytes)?;
        let mut inputs = Vec::new();
        let mut outputs = Vec::new();
        let mut name = String::new();
        let mut op_type = String::new();
        let mut other_fields = Vec::new();
        for f in fields {
            match (f.num, f.data) {
                (1, FieldData::Bytes(b)) => inputs.push(String::from_utf8_lossy(&b).into_owned()),
                (2, FieldData::Bytes(b)) => outputs.push(String::from_utf8_lossy(&b).into_owned()),
                (3, FieldData::Bytes(b)) => name = String::from_utf8_lossy(&b).into_owned(),
                (4, FieldData::Bytes(b)) => op_type = String::from_utf8_lossy(&b).into_owned(),
                (num, data) => other_fields.push(RawField {
                    num,
                    wire: f.wire,
                    data,
                }),
            }
        }
        Ok(Self {
            inputs,
            outputs,
            name,
            op_type,
            other_fields,
        })
    }

    fn encode(&self) -> Vec<u8> {
        let mut fields = Vec::with_capacity(
            self.inputs.len() + self.outputs.len() + self.other_fields.len() + 2,
        );
        for inp in &self.inputs {
            fields.push(field_str(1, inp));
        }
        for out in &self.outputs {
            fields.push(field_str(2, out));
        }
        if !self.name.is_empty() {
            fields.push(field_str(3, &self.name));
        }
        if !self.op_type.is_empty() {
            fields.push(field_str(4, &self.op_type));
        }
        fields.extend(self.other_fields.iter().cloned());
        encode_fields(&fields)
    }
}

fn parse_tensor_int64s(tensor_bytes: &[u8]) -> Result<Option<Vec<i64>>> {
    let fields = parse_fields(tensor_bytes)?;
    let mut dtype = 0u64;
    let mut vals = Vec::new();
    let mut raw: Option<Vec<u8>> = None;
    for f in fields {
        match (f.num, f.data) {
            (2, FieldData::Varint(v)) => dtype = v,
            (7, FieldData::Varint(v)) => vals.push(v as i64),
            (7, FieldData::Bytes(b)) => {
                // Packed varint int64_data
                let mut pos = 0;
                while pos < b.len() {
                    vals.push(read_varint(&b, &mut pos)? as i64);
                }
            }
            (9, FieldData::Bytes(b)) => raw = Some(b),
            _ => {}
        }
    }
    if dtype != ONNX_INT64 {
        return Ok(None);
    }
    if let Some(r) = raw
        && r.len().is_multiple_of(8)
    {
        vals.clear();
        for chunk in r.chunks_exact(8) {
            vals.push(i64::from_le_bytes(chunk.try_into().unwrap()));
        }
    }
    Ok(Some(vals))
}

fn extract_constant_int64s(node: &OnnxNode) -> Result<Option<Vec<i64>>> {
    if node.op_type != "Constant" {
        return Ok(None);
    }
    for f in &node.other_fields {
        if f.num != 5 {
            continue;
        }
        let FieldData::Bytes(ref attr_bytes) = f.data else {
            continue;
        };
        let afields = parse_fields(attr_bytes)?;
        let mut is_value = false;
        let mut tensor_bytes = None;
        for af in afields {
            match (af.num, af.data) {
                (1, FieldData::Bytes(b)) if b == b"value" => is_value = true,
                (5, FieldData::Bytes(b)) => tensor_bytes = Some(b),
                _ => {}
            }
        }
        if is_value && let Some(tb) = tensor_bytes {
            return parse_tensor_int64s(&tb);
        }
    }
    Ok(None)
}

fn make_int64_tensor_proto(name: &str, values: &[i64]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(values.len() * 8);
    for &v in values {
        raw.extend_from_slice(&v.to_le_bytes());
    }
    let mut fields = vec![
        field_varint(1, values.len() as u64), // dims = [len]
        field_varint(2, ONNX_INT64),          // data_type = INT64
    ];
    if !name.is_empty() {
        fields.push(field_str(8, name));
    }
    fields.push(field_bytes(9, raw)); // raw_data
    encode_fields(&fields)
}

fn convert_tensor_proto_fp32_to_fp16(tensor_bytes: &[u8]) -> Result<Vec<u8>> {
    let fields = parse_fields(tensor_bytes)?;
    let dtype = fields
        .iter()
        .find_map(|f| match (f.num, &f.data) {
            (2, FieldData::Varint(v)) => Some(*v),
            _ => None,
        })
        .unwrap_or(0);
    if dtype != ONNX_FLOAT {
        return Ok(tensor_bytes.to_vec());
    }

    let mut floats: Vec<f32> = Vec::new();
    let mut kept = Vec::with_capacity(fields.len());
    for f in fields {
        match (f.num, f.data) {
            (2, FieldData::Varint(_)) => kept.push(field_varint(2, ONNX_FLOAT16)),
            (4, FieldData::Fixed32(b)) => floats.push(f32::from_le_bytes(b)),
            (4, FieldData::Bytes(b)) if b.len().is_multiple_of(4) => {
                for c in b.chunks_exact(4) {
                    floats.push(f32::from_le_bytes(c.try_into().unwrap()));
                }
            }
            (9, FieldData::Bytes(b)) if b.len().is_multiple_of(4) => {
                for c in b.chunks_exact(4) {
                    floats.push(f32::from_le_bytes(c.try_into().unwrap()));
                }
            }
            (num, data) => kept.push(RawField {
                num,
                wire: f.wire,
                data,
            }),
        }
    }

    let mut raw16 = Vec::with_capacity(floats.len() * 2);
    for v in floats {
        raw16.extend_from_slice(&f32_to_f16_bits(v).to_le_bytes());
    }
    kept.push(field_bytes(9, raw16));
    Ok(encode_fields(&kept))
}

fn convert_constant_node_fp32_to_fp16(node: &mut OnnxNode) -> Result<()> {
    if node.op_type != "Constant" {
        return Ok(());
    }
    for f in &mut node.other_fields {
        if f.num != 5 {
            continue;
        }
        let FieldData::Bytes(ref attr_bytes) = f.data else {
            continue;
        };
        let mut afields = parse_fields(attr_bytes)?;
        let mut modified = false;
        for af in &mut afields {
            if af.num == 5
                && let FieldData::Bytes(ref tb) = af.data
            {
                let converted = convert_tensor_proto_fp32_to_fp16(tb)?;
                if converted != *tb {
                    af.data = FieldData::Bytes(converted);
                    modified = true;
                }
            }
        }
        if modified {
            f.data = FieldData::Bytes(encode_fields(&afields));
        }
    }
    Ok(())
}

fn make_cast_node(name: &str, input: &str, output: &str, to_dtype: u64) -> OnnxNode {
    let attr = encode_fields(&[
        field_str(1, "to"),
        field_varint(3, to_dtype),
        field_varint(20, 2), // AttributeType::INT = 2
    ]);
    OnnxNode {
        inputs: vec![input.to_owned()],
        outputs: vec![output.to_owned()],
        name: name.to_owned(),
        op_type: "Cast".to_owned(),
        other_fields: vec![field_bytes(5, attr)],
    }
}

fn rewrite_value_info(
    vi_bytes: &[u8],
    new_elem_type: Option<u64>,
    static_dims: Option<[i64; 4]>,
) -> Result<(String, Vec<u8>)> {
    let mut vfields = parse_fields(vi_bytes)?;
    let mut name = String::new();
    for vf in &mut vfields {
        match (vf.num, &mut vf.data) {
            (1, FieldData::Bytes(b)) => name = String::from_utf8_lossy(b).into_owned(),
            (2, FieldData::Bytes(type_bytes)) => {
                let mut tfields = parse_fields(type_bytes)?;
                for tf in &mut tfields {
                    if tf.num == 1
                        && let FieldData::Bytes(tt_bytes) = &mut tf.data
                    {
                        let mut ttfields = parse_fields(tt_bytes)?;
                        for ttf in &mut ttfields {
                            if ttf.num == 1
                                && let Some(et) = new_elem_type
                            {
                                ttf.data = FieldData::Varint(et);
                            } else if ttf.num == 2
                                && let Some(dims) = static_dims
                            {
                                let shape_fields: Vec<RawField> = dims
                                    .iter()
                                    .map(|&d| {
                                        let dim_msg = encode_fields(&[field_varint(1, d as u64)]);
                                        field_bytes(1, dim_msg)
                                    })
                                    .collect();
                                ttf.data = FieldData::Bytes(encode_fields(&shape_fields));
                            }
                        }
                        *tt_bytes = encode_fields(&ttfields);
                    }
                }
                *type_bytes = encode_fields(&tfields);
            }
            _ => {}
        }
    }
    Ok((name, encode_fields(&vfields)))
}

fn tensor_proto_name(tensor_bytes: &[u8]) -> Result<String> {
    for f in parse_fields(tensor_bytes)? {
        if f.num == 8
            && let FieldData::Bytes(b) = f.data
        {
            return Ok(String::from_utf8_lossy(&b).into_owned());
        }
    }
    Ok(String::new())
}

/// Trace a PyTorch negative-pad `Pad` node's `pads` input backwards to recover `[l, r, t, b]`
/// when all four spatial pad values are strictly negative.
fn trace_negative_spatial_pads(
    pads_tensor_name: &str,
    nodes: &[OnnxNode],
    producer: &HashMap<String, usize>,
) -> Result<Option<[i64; 4]>> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    queue.push_back(pads_tensor_name.to_owned());
    let mut found: Option<[i64; 4]> = None;

    while let Some(name) = queue.pop_front() {
        if !visited.insert(name.clone()) || visited.len() > 32 {
            continue;
        }
        let Some(&idx) = producer.get(&name) else {
            continue;
        };
        let node = &nodes[idx];
        match node.op_type.as_str() {
            "Constant" => {
                if let Some(vals) = extract_constant_int64s(node)?
                    && vals.len() == 4
                    && vals.iter().all(|&v| v < 0)
                {
                    let arr = [vals[0], vals[1], vals[2], vals[3]];
                    if found.is_some() {
                        return Ok(None); // Ambiguous
                    }
                    found = Some(arr);
                }
            }
            "Cast" | "Reshape" | "Transpose" | "Slice" | "Concat" => {
                // Only follow the primary data inputs (ignore shape/axis constants)
                for (i, inp) in node.inputs.iter().enumerate() {
                    if !inp.is_empty()
                        && (node.op_type == "Concat" || i == 0)
                        && !visited.contains(inp)
                    {
                        queue.push_back(inp.clone());
                    }
                }
            }
            "ConstantOfShape" => {}
            _ => return Ok(None),
        }
    }
    Ok(found)
}

/// Optimize a Waifu2x CUNet ONNX model in memory for single-subgraph CoreML / DirectML / CPU
/// execution. Returns `(optimized_onnx_bytes, stats)`.
pub(super) fn optimize_waifu2x_cunet_onnx(
    raw_onnx: &[u8],
    opts: OnnxOptOptions,
) -> Result<(Vec<u8>, OnnxOptStats)> {
    let mut model_fields = parse_fields(raw_onnx).context("Failed to parse ONNX ModelProto")?;
    let graph_field = model_fields
        .iter_mut()
        .find(|f| f.num == 7)
        .context("ONNX ModelProto missing graph field")?;
    let FieldData::Bytes(ref graph_bytes) = graph_field.data else {
        bail!("ONNX graph field is not length-delimited");
    };

    let gfields = parse_fields(graph_bytes).context("Failed to parse ONNX GraphProto")?;
    let mut nodes: Vec<OnnxNode> = Vec::new();
    let mut initializers: Vec<(String, Vec<u8>)> = Vec::new();
    let mut graph_inputs: Vec<Vec<u8>> = Vec::new();
    let mut graph_outputs: Vec<Vec<u8>> = Vec::new();
    let mut other_graph_fields: Vec<RawField> = Vec::new();

    for gf in gfields {
        match (gf.num, gf.data) {
            (1, FieldData::Bytes(b)) => nodes.push(OnnxNode::parse(&b)?),
            (5, FieldData::Bytes(b)) => {
                let name = tensor_proto_name(&b)?;
                initializers.push((name, b));
            }
            (11, FieldData::Bytes(b)) => graph_inputs.push(b),
            (12, FieldData::Bytes(b)) => graph_outputs.push(b),
            // Drop stale value_info (field 13) so ORT cleanly infers new Slice & FP16 types.
            (13, _) => {}
            (num, data) => other_graph_fields.push(RawField {
                num,
                wire: gf.wire,
                data,
            }),
        }
    }

    let orig_nodes = nodes.len();
    let mut producer: HashMap<String, usize> = HashMap::with_capacity(orig_nodes);
    for (idx, n) in nodes.iter().enumerate() {
        for out in &n.outputs {
            if !out.is_empty() {
                producer.insert(out.clone(), idx);
            }
        }
    }

    // Pass 1: Collapse SEBlock `Sigmoid -> [Shape/.../Expand] -> Mul` to direct broadcast `Mul`.
    let mut seblocks_collapsed = 0usize;
    let expand_to_sigmoid: HashMap<String, String> = nodes
        .iter()
        .filter(|n| n.op_type == "Expand" && !n.inputs.is_empty() && !n.outputs.is_empty())
        .filter_map(|n| {
            let src = &n.inputs[0];
            let p_idx = *producer.get(src)?;
            (nodes[p_idx].op_type == "Sigmoid").then(|| (n.outputs[0].clone(), src.clone()))
        })
        .collect();

    for n in &mut nodes {
        if n.op_type == "Mul" && n.inputs.len() == 2 {
            for inp in &mut n.inputs {
                if let Some(sig_out) = expand_to_sigmoid.get(inp) {
                    *inp = sig_out.clone();
                    seblocks_collapsed += 1;
                }
            }
        }
    }

    // Pass 2: Replace negative-padding `Pad` chains with native ONNX `Slice` ops.
    let mut neg_pads_replaced = 0usize;
    let mut new_initializers: Vec<(String, Vec<u8>)> = Vec::new();
    for idx in 0..nodes.len() {
        if nodes[idx].op_type != "Pad" || nodes[idx].inputs.len() < 2 {
            continue;
        }
        let pads_in = nodes[idx].inputs[1].clone();
        let Some([pl, pr, pt, pb]) = trace_negative_spatial_pads(&pads_in, &nodes, &producer)?
        else {
            continue;
        };
        let data_in = nodes[idx].inputs[0].clone();
        let out_name = nodes[idx].outputs.first().cloned().unwrap_or_default();
        let tag = neg_pads_replaced;
        let starts_name = format!("kt_opt_slice_starts_{tag}");
        let ends_name = format!("kt_opt_slice_ends_{tag}");
        let axes_name = format!("kt_opt_slice_axes_{tag}");

        new_initializers.push((
            starts_name.clone(),
            make_int64_tensor_proto(&starts_name, &[-pt, -pl]),
        ));
        new_initializers.push((
            ends_name.clone(),
            make_int64_tensor_proto(&ends_name, &[pb, pr]),
        ));
        new_initializers.push((
            axes_name.clone(),
            make_int64_tensor_proto(&axes_name, &[2, 3]),
        ));

        nodes[idx] = OnnxNode {
            inputs: vec![data_in, starts_name, ends_name, axes_name],
            outputs: vec![out_name],
            name: format!("kt_opt_crop_slice_{tag}"),
            op_type: "Slice".to_owned(),
            other_fields: Vec::new(),
        };
        neg_pads_replaced += 1;
    }

    // Pass 3: Dead Code Elimination walking backward from graph outputs.
    let mut output_names: Vec<String> = Vec::with_capacity(graph_outputs.len());
    for ob in &graph_outputs {
        let (name, _) = rewrite_value_info(ob, None, None)?;
        output_names.push(name);
    }

    let mut prod_post: HashMap<String, usize> = HashMap::with_capacity(nodes.len());
    for (idx, n) in nodes.iter().enumerate() {
        for out in &n.outputs {
            if !out.is_empty() {
                prod_post.insert(out.clone(), idx);
            }
        }
    }

    let mut reachable_nodes = vec![false; nodes.len()];
    let mut reachable_tensors: HashSet<String> = HashSet::new();
    let mut q = VecDeque::new();
    for oname in &output_names {
        reachable_tensors.insert(oname.clone());
        q.push_back(oname.clone());
    }
    while let Some(tname) = q.pop_front() {
        if let Some(&nidx) = prod_post.get(&tname)
            && !reachable_nodes[nidx]
        {
            reachable_nodes[nidx] = true;
            for inp in &nodes[nidx].inputs {
                if !inp.is_empty() && reachable_tensors.insert(inp.clone()) {
                    q.push_back(inp.clone());
                }
            }
        }
    }

    let mut kept_nodes: Vec<OnnxNode> = nodes
        .into_iter()
        .enumerate()
        .filter_map(|(i, n)| reachable_nodes[i].then_some(n))
        .collect();
    initializers.retain(|(name, _)| reachable_tensors.contains(name));
    initializers.extend(new_initializers);

    // Pass 4: Optional FP16 conversion + static shape stamping.
    let input_names: Vec<String> = graph_inputs
        .iter()
        .map(|ib| Ok(rewrite_value_info(ib, None, None)?.0))
        .collect::<Result<_>>()?;

    let io_elem_type = if opts.to_fp16 && opts.fp16_io {
        Some(ONNX_FLOAT16)
    } else {
        None
    };

    if opts.to_fp16 {
        // ONNX `Resize` requires its `roi` (input 1) and `scales` (input 2) tensors to stay FP32.
        let mut keep_fp32: HashSet<String> = HashSet::new();
        for n in &kept_nodes {
            if n.op_type == "Resize" {
                for inp in n.inputs.iter().skip(1).take(2) {
                    if !inp.is_empty() {
                        keep_fp32.insert(inp.clone());
                    }
                }
            }
        }
        for (name, tb) in &mut initializers {
            if !keep_fp32.contains(name) {
                *tb = convert_tensor_proto_fp32_to_fp16(tb)?;
            }
        }
        for n in &mut kept_nodes {
            if !n.outputs.iter().any(|o| keep_fp32.contains(o)) {
                convert_constant_node_fp32_to_fp16(n)?;
            }
        }
        if !opts.fp16_io {
            // Keep FP32 external I/O and bracket the FP16 core with 2 lightweight Cast nodes.
            if let Some(in_name) = input_names.first() {
                let fp16_in = format!("{in_name}_kt_fp16");
                for n in &mut kept_nodes {
                    for inp in &mut n.inputs {
                        if inp == in_name {
                            *inp = fp16_in.clone();
                        }
                    }
                }
                kept_nodes.insert(
                    0,
                    make_cast_node("kt_cast_in_fp16", in_name, &fp16_in, ONNX_FLOAT16),
                );
            }
            if let Some(out_name) = output_names.first() {
                let fp16_out = format!("{out_name}_kt_fp16");
                for n in &mut kept_nodes {
                    for out in &mut n.outputs {
                        if out == out_name {
                            *out = fp16_out.clone();
                        }
                    }
                }
                kept_nodes.push(make_cast_node(
                    "kt_cast_out_fp32",
                    &fp16_out,
                    out_name,
                    ONNX_FLOAT,
                ));
            }
        }
    }

    // Stamp exact static input & output dimensions when requested.
    let static_out_shape = opts.static_output_shape.or_else(|| {
        opts.static_input_shape
            .map(|[n, c, h, w]| [n, c, (h - 36) * 2, (w - 36) * 2])
    });
    let mut out_graph_inputs = Vec::with_capacity(graph_inputs.len());
    for (idx, ib) in graph_inputs.iter().enumerate() {
        let s = if idx == 0 {
            opts.static_input_shape
        } else {
            None
        };
        let (_, rewritten) = rewrite_value_info(ib, io_elem_type, s)?;
        out_graph_inputs.push(rewritten);
    }
    let mut out_graph_outputs = Vec::with_capacity(graph_outputs.len());
    for (idx, ob) in graph_outputs.iter().enumerate() {
        let s = if idx == 0 { static_out_shape } else { None };
        let (_, rewritten) = rewrite_value_info(ob, io_elem_type, s)?;
        out_graph_outputs.push(rewritten);
    }

    let opt_nodes = kept_nodes.len();
    let mut new_gfields = Vec::with_capacity(
        kept_nodes.len()
            + initializers.len()
            + out_graph_inputs.len()
            + out_graph_outputs.len()
            + other_graph_fields.len(),
    );
    for n in &kept_nodes {
        new_gfields.push(field_bytes(1, n.encode()));
    }
    for (_, tb) in &initializers {
        new_gfields.push(field_bytes(5, tb.clone()));
    }
    for ib in out_graph_inputs {
        new_gfields.push(field_bytes(11, ib));
    }
    for ob in out_graph_outputs {
        new_gfields.push(field_bytes(12, ob));
    }
    new_gfields.extend(other_graph_fields);

    graph_field.data = FieldData::Bytes(encode_fields(&new_gfields));
    let out_bytes = encode_fields(&model_fields);

    Ok((
        out_bytes,
        OnnxOptStats {
            orig_nodes,
            opt_nodes,
            seblocks_collapsed,
            neg_pads_replaced,
            fp16_converted: opts.to_fp16,
        },
    ))
}
