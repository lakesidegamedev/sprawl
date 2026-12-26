// Cel shader: three stepped tones per face, hard shadows from one sun, and an ink edge pass.

struct Globals {
    view_proj: mat4x4<f32>,
    light_vp: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    previous_view_proj: mat4x4<f32>,
    eye: vec4<f32>,     // xyz camera position, w near plane
    fog: vec4<f32>,     // rgb atmospheric light, w mist density
    terrain: vec4<f32>, // elevation base and range, inverse map size and texture size
    local_lights: vec4<f32>, // world tile origin, streetlight and headlight strength, contact shade on
    resolve: vec4<f32>, // xy native to world pixel conversion
    sun: vec4<f32>,    // xyz toward the sun, w shadow texel size in metres
    ink: vec4<f32>,    // rgb ink colour, a ink width in pixels (1 or 2)
    shade: vec4<f32>,  // x multiplier for a shadowed face, y shadow depth bias, z seasonal blend, w overcast
    screen: vec4<f32>, // width, height of the main targets
    tone: vec4<f32>,   // rgb flat tint of the whole picture, a share of lit windows
    look: vec4<f32>,   // x season (1 autumn, 2 spring, 3 summer), y snow, z map view (desaturate), w share of lamps and vehicle lights on (0 to 1)
    wx: vec4<f32>,     // x snow cover 0 to 1, y wet ground, zw wind (east, north) in m/s
    precipitation: vec4<f32>, // rain, snow and the lower corner of the weather grid
    weather_flow: vec4<f32>,   // wind displacement, storm strength and tilt shift
    lightning: vec4<f32>,     // strike position and intensity, w ink softness
    temporal: vec4<f32>,     // history weight, bloom intensity, exposure, tone mapping
    seasons: vec4<f32>,      // x 1 when a calendar is running, so season 0 is a real winter, y 1 for the wide occlusion band, z 1 for all occlusion (picture switches)
    hdr_clouds: vec4<f32>,   // x cloud quality (0..3), y bloom strength, z HDR/EDR output flag, w atmospheric lighting on
    rock: array<vec4<f32>, 8>, // rows 0 to 3 strata colours, 4 talus, 5 (snow line, tree line, band height, on), 6 (snow rgb, winter drop)
};

// ---- HDR colour space, phase functions, microfacet specular & AgX ----

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow(max((c + 0.055) / 1.055, vec3<f32>(0.0)), vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0));
    let lo = x * 12.92;
    let hi = 1.055 * pow(x, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, x <= vec3<f32>(0.0031308));
}

fn ign(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

fn hg_phase(cos_theta: f32, ecc: f32) -> f32 {
    let g2 = ecc * ecc;
    let denom = max(0.001, 1.0 + g2 - 2.0 * ecc * cos_theta);
    return (1.0 - g2) / (4.0 * 3.14159265 * pow(denom, 1.5));
}

fn ggx_specular(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, rough: f32, f0: f32) -> f32 {
    let ndl = max(dot(n, l), 0.0);
    let ndv = max(dot(n, v), 0.0);
    if (ndl <= 0.001 || ndv <= 0.001) {
        return 0.0;
    }
    let h = normalize(v + l);
    let ndh = max(dot(n, h), 0.0);
    let vdh = max(dot(v, h), 0.0);
    let a = max(rough * rough, 0.002);
    let a2 = a * a;
    let d_denom = ndh * ndh * (a2 - 1.0) + 1.0;
    let d = a2 / max(0.0001, 3.14159265 * d_denom * d_denom);
    let k = (rough + 1.0) * (rough + 1.0) * 0.125;
    let g1 = ndl / (ndl * (1.0 - k) + k);
    let g2 = ndv / (ndv * (1.0 - k) + k);
    let f = f0 + (1.0 - f0) * pow(1.0 - vdh, 5.0);
    return min(8.0, d * g1 * g2 * f / max(0.001, 4.0 * ndl * ndv));
}

// AgX filmic tone mapping (inset -> log2 -> 6th-order sigmoid -> outset + gentle look punch).
fn agx_contrast(x: vec3<f32>) -> vec3<f32> {
    let x2 = x * x;
    let x4 = x2 * x2;
    return 15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x - 0.00232;
}

fn agx_tonemap(color: vec3<f32>) -> vec3<f32> {
    let inset = mat3x3<f32>(
        vec3<f32>(0.84247906, 0.04232824, 0.04237565),
        vec3<f32>(0.07843360, 0.87846864, 0.07843360),
        vec3<f32>(0.07922375, 0.07916613, 0.87914297),
    );
    let outset = mat3x3<f32>(
        vec3<f32>(1.19687900, -0.05289685, -0.05297163),
        vec3<f32>(-0.09802088, 1.15190313, -0.09804345),
        vec3<f32>(-0.09902974, -0.09896118, 1.15107368),
    );
    // Exact Blender AgX log2 encoding range so middle grey (0.18) stays properly exposed.
    let min_ev = -12.47393;
    let max_ev = 4.026069;
    var c = inset * max(color, vec3<f32>(0.0));
    c = clamp(log2(max(c, vec3<f32>(1e-6))), vec3<f32>(min_ev), vec3<f32>(max_ev));
    c = (c - min_ev) / (max_ev - min_ev);
    c = agx_contrast(c);
    c = max(outset * c, vec3<f32>(0.0));
    // Convert AgX display-encoded curve back to linear, apply gentle punch, clamp to SDR linear.
    c = pow(c, vec3<f32>(2.2));
    let luma = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
    c = max(vec3<f32>(0.0), mix(vec3<f32>(luma), c, 1.18));
    return clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
}

// Extended dynamic range mapping for linear Rgba16Float HDR displays (preserves headroom to ~2.5x white).
fn agx_hdr_edr(color: vec3<f32>) -> vec3<f32> {
    let x = max(color, vec3<f32>(0.0));
    let peak = max(x.r, max(x.g, x.b));
    let ceiling = 2.5;
    let shoulder = max(0.0, peak - 1.0);
    let mapped = min(peak, 1.0) + (ceiling - 1.0) * (shoulder / (shoulder + (ceiling - 1.0)));
    return x * (mapped / max(peak, 0.0001));
}

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var shadow_tex: texture_depth_2d;
@group(0) @binding(2) var shadow_cmp: sampler_comparison;
@group(0) @binding(5) var lights_tex: texture_2d<f32>;
@group(0) @binding(6) var reflection_probes: texture_2d<f32>;
@group(0) @binding(7) var cloud_tex: texture_3d<f32>;
@group(0) @binding(8) var cloud_sampler: sampler;

struct VIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) id: u32,
};

struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) @interpolate(flat) id: u32,
    @location(4) dist: f32,
    @location(5) @interpolate(flat) tint: u32,
    @location(6) @interpolate(flat) room_anchor: vec3<f32>,
};

// Tree crowns lean downwind and sway with the wind's strength. Only leaf-coloured vertices move.
fn sway(p: vec3<f32>, c: vec3<f32>) -> vec3<f32> {
    let w = g.wx.zw;
    if (abs(w.x) + abs(w.y) < 0.5) {
        return p;
    }
    if (leaf_step(c, 88.0, 150.0, 76.0) < 0 && leaf_step(c, 70.0, 128.0, 66.0) < 0
        && leaf_step(c, 100.0, 168.0, 58.0) < 0) {
        return p;
    }
    let k = 0.045 * (1.0 + 0.5 * sin(g.screen.w * 2.3 + p.x * 0.21 + p.y * 0.17));
    return vec3<f32>(p.x + w.x * k, p.y + w.y * k, p.z);
}

// Where a broadleaf crown has lost its leaves the vertex is thrown outside the view, so every
// triangle of the crown collapses to nothing and casts no shadow. The bark skeleton inside it
// is left standing. All of a crown's vertices share a colour family, so a face never mixes.
fn crown_colour(c: vec3<f32>) -> bool {
    return leaf_step(c, 88.0, 150.0, 76.0) >= 0 || leaf_step(c, 70.0, 128.0, 66.0) >= 0;
}

fn haze_step(c: vec3<f32>, r: f32, gr: f32, b: f32) -> i32 {
    let d = c * 255.0 - vec3<f32>(r, gr, b);
    if (abs(d.x) < 0.6 && abs(d.y) < 0.6 && d.z > 7.4 && d.z < 11.6) {
        return i32(round(d.z)) - 8;
    }
    return -1;
}

// 1 while the leaves are on, 0 when they are down. Neighbourhoods turn at different moments
// (the same landscape field the palettes use), so leaves come and go patch by patch.
fn leaf_presence(world: vec3<f32>) -> f32 {
    let season = i32(g.look.x + 0.5);
    if (g.seasons.x < 0.5) { return 1.0; }
    // leaves drop early in the winter weeks and return late in the spring ones
    if (season == 0) { return 1.0 - smoothstep(0.05, 0.65, season_phase(world)); }
    if (season == 2) { return smoothstep(0.35, 0.95, season_phase(world)); }
    return 1.0;
}

// `limit` is the leaf cover below which the crown is dropped: a thinning crown stops casting its
// solid shadow earlier than it stops being drawn.
fn crown_gone(c: vec3<f32>, world: vec3<f32>, limit: f32) -> bool {
    if (g.look.z > 0.5 || (g.look.x > 0.5 && g.look.x < 1.5) || (g.look.x > 2.5)) {
        return false;
    }
    return crown_colour(c) && leaf_presence(world) < limit;
}

const FOLDED: vec4<f32> = vec4<f32>(2.0, 2.0, 2.0, 1.0);

@vertex
fn vs_main(v: VIn) -> VOut {
    var o: VOut;
    let p = sway(v.pos, v.color.rgb * 255.0);
    o.clip = g.view_proj * vec4<f32>(p, 1.0);
    if (crown_gone(v.color.rgb, p, 0.02)) {
        o.clip = FOLDED;
    }
    o.world = p;
    o.normal = v.normal;
    o.color = v.color;
    o.id = v.id;
    o.dist = o.clip.w;
    o.tint = 0u;
    o.room_anchor = v.pos;
    return o;
}

struct Inst {
    @location(4) pos_theta: vec4<f32>,
    @location(5) scale: f32,
    @location(6) tint: u32,
    @location(7) id: u32,
};

fn inst_world(v: VIn, i: Inst) -> vec3<f32> {
    let s = sin(i.pos_theta.w);
    let c = cos(i.pos_theta.w);
    let p = v.pos * i.scale;
    return vec3<f32>(i.pos_theta.x + c * p.x - s * p.y, i.pos_theta.y + s * p.x + c * p.y, i.pos_theta.z + p.z);
}

@vertex
fn vs_inst(v: VIn, i: Inst) -> VOut {
    var o: VOut;
    let w = inst_world(v, i);
    let s = sin(i.pos_theta.w);
    let c = cos(i.pos_theta.w);
    o.clip = g.view_proj * vec4<f32>(w, 1.0);
    if (crown_gone(v.color.rgb, w, 0.02)) {
        o.clip = FOLDED;
    }
    o.world = w;
    o.normal = vec3<f32>(c * v.normal.x - s * v.normal.y, s * v.normal.x + c * v.normal.y, v.normal.z);
    o.color = v.color;
    if (v.id == 16777215u) {
        o.id = v.id;
    } else {
        o.id = v.id + i.id;
    }
    o.dist = o.clip.w;
    o.tint = i.tint;
    o.room_anchor = w;
    return o;
}

@vertex
fn vs_inst_shadow(v: VIn, i: Inst) -> @builtin(position) vec4<f32> {
    let w = inst_world(v, i);
    if (crown_gone(v.color.rgb, w, 0.6)) {
        return FOLDED;
    }
    return g.light_vp * vec4<f32>(w, 1.0);
}

@vertex
fn vs_shadow(v: VIn) -> @builtin(position) vec4<f32> {
    let p = sway(v.pos, v.color.rgb * 255.0);
    if (crown_gone(v.color.rgb, p, 0.6)) {
        return FOLDED;
    }
    return g.light_vp * vec4<f32>(p, 1.0);
}

// Fraction of the comparison footprint that the sun reaches.
fn lit(world: vec3<f32>, n: vec3<f32>) -> f32 {
    if (g.sun.z <= 0.03 || g.shade.x >= 0.985) {
        return 1.0;
    }
    let p = world + n * g.sun.w * 1.5;
    let c = g.light_vp * vec4<f32>(p, 1.0);
    let uv = vec2<f32>(c.x * 0.5 + 0.5, 0.5 - c.y * 0.5);
    let boundary = min(min(uv.x, 1.0 - uv.x), min(uv.y, 1.0 - uv.y));
    if (boundary <= 0.0 || c.z < 0.0 || c.z > 1.0) {
        return 1.0;
    }
    // Rotated Poisson-disk PCF eliminates texel stair-stepping across roofs and slopes.
    let shadow_dim = textureDimensions(shadow_tex).x;
    let texel = 1.0 / f32(shadow_dim);
    let depth = c.z - g.shade.y;
    let coverage = smoothstep(0.0, 6.0 * texel, boundary);
    let centre = textureSampleCompareLevel(shadow_tex, shadow_cmp, uv, depth);
    if (shadow_dim <= 1024u || (g.resolve.w < 0.5 && g.local_lights.w < 0.5)) {
        return mix(1.0, centre, coverage);
    }
    let angle = ign(world.xy * 13.7 + world.z * 7.3) * 6.2831853;
    let cs = cos(angle);
    let sn = sin(angle);
    let rot = mat2x2<f32>(vec2<f32>(cs, sn), vec2<f32>(-sn, cs));
    let taps = array<vec2<f32>, 8>(
        vec2<f32>(-0.707, 0.707),
        vec2<f32>(0.707, 0.707),
        vec2<f32>(-0.707, -0.707),
        vec2<f32>(0.707, -0.707),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, -1.0),
        vec2<f32>(-1.0, 0.0),
        vec2<f32>(1.0, 0.0),
    );
    var sum = centre * 2.0;
    let inner = texel * 1.45;
    for (var i = 0; i < 4; i++) {
        sum += textureSampleCompareLevel(shadow_tex, shadow_cmp, uv + rot * taps[i] * inner, depth);
    }
    if (g.resolve.w < 0.5) {
        return mix(1.0, sum / 6.0, coverage);
    }
    let far_depth = depth - g.shade.y * 1.4;
    let outer = texel * 2.8;
    for (var i = 4; i < 8; i++) {
        sum += textureSampleCompareLevel(shadow_tex, shadow_cmp, uv + rot * taps[i] * outer, far_depth);
    }
    return mix(1.0, sum / 10.0, coverage);
}

fn packed_surface(n: vec3<f32>, material: u32) -> u32 {
    let sum = abs(n.x) + abs(n.y) + abs(n.z);
    let normal = n / max(sum, 0.001);
    let face = select(normal.xy, (1.0 - abs(normal.yx)) * sign(normal.xy + 0.0001), normal.z < 0.0);
    let uv = vec2<u32>(round((face * 0.5 + 0.5) * 7.0));
    return ((material & 3u) << 30u) | (uv.y << 27u) | (uv.x << 24u);
}

fn surface_normal(value: u32) -> vec3<f32> {
    let uv = vec2<f32>(f32((value >> 24u) & 7u), f32((value >> 27u) & 7u)) * (2.0 / 7.0) - 1.0;
    let z = 1.0 - abs(uv.x) - abs(uv.y);
    let fold = max(0.0, -z);
    return normalize(vec3<f32>(uv - sign(uv) * fold, z));
}

struct FOut {
    @location(0) colour: vec4<f32>,
    @location(1) aux: vec4<u32>,
};

fn hash_u(x: u32) -> u32 {
    var h = x * 747796405u + 2891336453u;
    h = ((h >> ((h >> 28u) + 4u)) ^ h) * 277803737u;
    return (h >> 22u) ^ h;
}

fn near(c: vec3<f32>, r: f32, gr: f32, b: f32) -> bool {
    let d = abs(c * 255.0 - vec3<f32>(r, gr, b));
    return d.x < 1.6 && d.y < 1.6 && d.z < 1.6;
}

// Tree leaf colours differ by 0 to 3 in blue; returns that step, or -1 for not a leaf.
fn leaf_step(c: vec3<f32>, r: f32, gr: f32, b: f32) -> i32 {
    let d = c * 255.0 - vec3<f32>(r, gr, b);
    if (abs(d.x) < 0.6 && abs(d.y) < 0.6 && d.z > -0.6 && d.z < 3.6) {
        return i32(round(d.z));
    }
    return -1;
}

fn autumn_leaf(step: i32, dark: bool) -> vec3<f32> {
    var c = vec3<f32>(214.0, 120.0, 36.0);
    if (step == 1) { c = vec3<f32>(204.0, 164.0, 44.0); }
    if (step == 2) { c = vec3<f32>(172.0, 66.0, 40.0); }
    if (step == 3) { c = vec3<f32>(150.0, 150.0, 52.0); }
    if (dark) { c = c * 0.85; }
    return c / 255.0;
}

// Marker colours that only show in their season: fallen leaves (autumn), a lamp's pool of light
// (night), snow banked along the road edge (winter). The blue channel of a leaf patch carries
// the tree's colour step.
fn patch_step(c: vec3<f32>) -> i32 {
    return leaf_step(c, 250.0, 126.0, 16.0);
}

// ---- ground grain: stepped patches and tufts on natural ground, so fields, grass, sand and
// snow are not flat colour. Stepped like the rest of the cel look: no blur, no haze.

fn hash2(p: vec2<i32>) -> f32 {
    let h = hash_u(bitcast<u32>(p.x) * 73856093u ^ bitcast<u32>(p.y) * 19349663u);
    return f32(h % 10000u) / 10000.0;
}

fn vnoise(p: vec2<f32>) -> f32 {
    let i = vec2<i32>(floor(p));
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash2(i);
    let b = hash2(i + vec2<i32>(1, 0));
    let c = hash2(i + vec2<i32>(0, 1));
    let d = hash2(i + vec2<i32>(1, 1));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

fn cloud_base() -> f32 {
    return max(0.0, g.terrain.x) + 115.0;
}

fn cloud_thickness() -> f32 {
    return 210.0;
}

// Cover opens and closes gaps inside a deck at a fixed elevation. The wind
// carries the entire form while height-dependent shear pulls the crowns ahead.
fn cloud_drift() -> vec2<f32> {
    return g.screen.w * vec2<f32>(1.55, 0.55) + g.weather_flow.xy;
}

fn cloud_field(xy: vec2<f32>, layer: f32) -> f32 {
    let shear = clamp(g.wx.zw, vec2<f32>(-9.0), vec2<f32>(9.0)) * (3.2 + 4.5 * layer);
    let p = xy - cloud_drift() - shear;
    return vnoise(p * 0.0032) * 0.62
        + vnoise(p * 0.0085 + vec2<f32>(8.7, 11.3)) * 0.26
        + vnoise(p * 0.021 + vec2<f32>(19.1, 3.7)) * 0.12;
}

fn cloud_threshold() -> f32 {
    return mix(0.92, 0.38, g.shade.w);
}

fn cloud_density(point: vec3<f32>, detail: f32) -> f32 {
    let height = point.z - cloud_base();
    let layer = height / cloud_thickness();
    if (layer <= 0.0 || layer >= 1.0) {
        return 0.0;
    }

    let field = cloud_field(point.xy, layer);
    // Preserve dramatic breaks between storm cells and fair-weather cumulus towers.
    let threshold = cloud_threshold() + (1.0 - field) * (1.0 - field) * 0.22 * g.weather_flow.z;
    if (field < threshold - 0.19) {
        return 0.0;
    }

    let time = g.screen.w;
    let wind = clamp(g.wx.zw, vec2<f32>(-9.0), vec2<f32>(9.0));
    let p = point.xy - cloud_drift() - wind * (3.5 + 5.0 * layer);
    let billow_pos = vec3<f32>(p + height * vec2<f32>(0.45, -0.32),
        height * 0.92 - time * 0.95 + 92.0);
    // R = Perlin-Worley base, G = low Worley, B = mid folds, A = wispy erosion.
    let base_noise = textureSampleLevel(cloud_tex, cloud_sampler, billow_pos / 560.0, 0.0);
    let anvil = smoothstep(0.26, 0.78, base_noise.r * 0.62 + field * 0.44);
    let ceiling = mix(0.46, 1.0, anvil);
    // Flat cumulus condensation base tapering into billowed cauliflower tops.
    let bottom_fade = smoothstep(0.0, 0.13, layer);
    let top_fade = 1.0 - smoothstep(ceiling - 0.36, ceiling, layer);
    let vertical = bottom_fade * top_fade;

    var shape = field + (base_noise.r - 0.5) * 0.54 + (base_noise.g - 0.5) * 0.14;
    if (detail > 0.0 && shape < threshold + 0.32) {
        let fine_pos = billow_pos + time * vec3<f32>(2.1, -0.9, -0.5);
        let erosion = textureSampleLevel(cloud_tex, cloud_sampler, fine_pos / 155.0, 0.0);
        let worley_fbm = erosion.g * 0.52 + erosion.b * 0.32 + erosion.a * 0.16;
        // More billowing erosion near cloud edges and tops; denser interiors stay solid.
        let edge_mask = 1.0 - smoothstep(threshold + 0.04, threshold + 0.30, shape);
        let height_mod = mix(0.65, 1.25, layer);
        shape -= (1.0 - worley_fbm) * 0.24 * edge_mask * height_mod * detail;
    }
    let mass = smoothstep(threshold - 0.04, threshold + 0.14, shape);
    let extinction = mass * mix(0.32, 1.35, mass);
    return extinction * vertical * smoothstep(threshold - 0.17, threshold - 0.07, field);
}

fn cloud_sunlight(world: vec3<f32>) -> f32 {
    if (g.hdr_clouds.x < 0.5 || g.shade.w <= 0.10 || g.sun.z <= 0.035 || g.look.z > 0.5) {
        return 1.0;
    }
    let level = cloud_base() + cloud_thickness() * 0.44;
    // Project along the real sun direction so cloud shadows track the sun across the map.
    let travel = max(0.0, level - world.z) / max(g.sun.z, 0.20);
    let shadow_xy = world.xy + g.sun.xy * min(travel, 1200.0);
    let field = cloud_field(shadow_xy, 0.44);
    let threshold = cloud_threshold();
    let shadow = smoothstep(threshold - 0.09, threshold + 0.21, field);
    let below = 1.0 - smoothstep(level - 12.0, level + 36.0, world.z);
    let cover = smoothstep(0.10, 0.34, g.shade.w);
    let sun_fade = smoothstep(0.035, 0.20, g.sun.z);
    return 1.0 - shadow * below * cover * sun_fade * 0.26;
}

// High-altitude sunlit cirrus wisps across the sky dome (catches vivid sunset colour in HDR).
fn cloud_cirrus(eye: vec3<f32>, dir: vec3<f32>) -> vec3<f32> {
    if (dir.z <= 0.03 || g.hdr_clouds.x < 0.5) {
        return vec3<f32>(0.0);
    }
    let altitude = cloud_base() + 560.0;
    let t = (altitude - eye.z) / dir.z;
    if (t <= 0.0) {
        return vec3<f32>(0.0);
    }
    let hit = eye.xy + dir.xy * min(t, 18000.0);
    let drift = g.screen.w * vec2<f32>(0.85, 0.30) + g.weather_flow.xy * 0.35;
    let p = (hit - drift) * vec2<f32>(0.00028, 0.00062);
    let warp = vec2<f32>(vnoise(p * 1.4 + vec2<f32>(4.2, 9.1)), vnoise(p * 1.8 - vec2<f32>(7.3, 2.5)));
    let wisp = vnoise((p + warp * 0.65) * 2.2) * 0.62 + vnoise((p + warp * 0.35) * 5.7) * 0.38;
    let mask = smoothstep(0.56, 0.84, wisp) * smoothstep(0.03, 0.22, dir.z) * (1.0 - smoothstep(0.55, 0.95, g.shade.w) * 0.8);
    let day = smoothstep(-0.08, 0.25, g.sun.z);
    let sunset = (1.0 - smoothstep(0.02, 0.38, g.sun.z)) * smoothstep(-0.06, 0.14, g.sun.z);
    let toward = pow(max(0.0, dot(dir, g.sun.xyz)), 6.0);
    let base_col = mix(vec3<f32>(0.03, 0.045, 0.085), vec3<f32>(0.92, 0.94, 0.98), day);
    let warm_col = vec3<f32>(1.65, 0.68, 0.34) * sunset * (0.45 + 1.15 * toward);
    return (base_col * 0.55 + warm_col) * mask * 0.62;
}

// Natural ground (grass, fields, sand, dirt, snow), not roads, pavements, markings or water.
fn natural(c: vec3<f32>) -> bool {
    let hi = max(c.r, max(c.g, c.b));
    let lo = min(c.r, min(c.g, c.b));
    let snowy = lo > 0.88 && c.b >= c.r;
    let watery = c.b > c.g + 0.04 && c.b > c.r + 0.04;
    return (hi - lo > 0.055 || snowy) && !watery;
}

// Ground kinds, told from the base colour before the season changes it.
// 0 other, 1 grass, 2 field, 3 sand, 4 park lawn, 5 bare earth.
fn ground_kind(c: vec3<f32>) -> i32 {
    if (near(c, 96.0, 176.0, 84.0)) { return 4; }
    if (near(c, 176.0, 198.0, 106.0) || near(c, 198.0, 186.0, 124.0) || near(c, 140.0, 172.0, 96.0)
        || near(c, 168.0, 190.0, 110.0) || near(c, 206.0, 194.0, 140.0) || near(c, 128.0, 164.0, 88.0) || near(c, 222.0, 194.0, 100.0) || near(c, 170.0, 134.0, 94.0)) {
        return 2;
    }
    if (near(c, 214.0, 200.0, 150.0) || near(c, 226.0, 208.0, 150.0) || near(c, 206.0, 196.0, 150.0)) { return 3; }
    if (is_green(c)) { return 1; }
    if (natural(c)) { return 5; }
    return 0;
}

// Terrain detail is filtered by the world-space footprint of a screen pixel.
fn ground_detail(col: vec3<f32>, base: vec3<f32>, kind: i32, w: vec2<f32>, dist: f32, footprint: f32, slope: f32, snowy: bool) -> vec3<f32> {
    var c = col;
    if (snowy) {
        let reach = 1.0 - smoothstep(1.2, 4.5, footprint);
        if (reach == 0.0) {
            return c;
        }
        // Constant in world space and gradually filtered on grazing slopes.
        let away = -normalize(g.sun.xy + vec2<f32>(0.0001, 0.0)) * 2.4;
        let lee = clamp((vnoise(w / 12.0) - vnoise((w + away) / 12.0)) * 3.5, 0.0, 1.0);
        return c * mix(vec3<f32>(1.0), vec3<f32>(0.947, 0.970, 1.0), lee * reach);
    }
    if (kind == 1 || kind == 4) {
        // Grassland: a continuous spectrum of variation instead of two glade sizes, so the
        // ground reads as pasture with lusher hollows and drier rises, not as painted blots.
        let rich = g.resolve.w > 0.5 || g.local_lights.w > 0.5;
        var warp = vec2<f32>(0.0);
        if (rich) {
            warp = vec2<f32>(vnoise(w / 97.0 + vec2<f32>(13.0, 5.0)), vnoise(w / 97.0 + vec2<f32>(-7.0, 31.0))) - 0.5;
        }
        let broad = vnoise(w / 260.0 + vec2<f32>(4.1, 22.8));
        let field = vnoise((w + warp * 70.0) / 74.0);
        let glade = vnoise((w + warp * 24.0) / 21.0 + vec2<f32>(9.0, 2.0));
        var clump = 0.5;
        if (rich) {
            clump = vnoise(w / 6.1 + vec2<f32>(3.0, 17.0));
        }
        let meadow = broad * 0.40 + field * 0.33 + glade * 0.18 + clump * 0.09;
        let lush_green = vec3<f32>(0.25, 0.39, 0.21);
        let dry_green = vec3<f32>(0.46, 0.48, 0.28);
        let seasonal = mix(lush_green, dry_green, smoothstep(0.24, 0.78, meadow));
        var grass = mix(c, seasonal * (c.g / 0.66), select(0.70, 0.45, kind == 4));
        let detail = 1.0 - smoothstep(0.06, 0.32, footprint);
        let tufts = 1.0 - smoothstep(0.18, select(0.68, 0.95, rich), footprint);
        var grain = 0.0;
        if (tufts > 0.0) {
            // tussocks about a metre and a half across, combed a little by the wind
            let comb = w + vec2<f32>(w.y * 0.28, 0.0);
            let tussock = vnoise(comb / vec2<f32>(1.9, 1.3) + vec2<f32>(2.9, -8.1));
            grain += (tussock - 0.5) * 0.17 * tufts;
        }
        if (detail > 0.0) {
            grain += (vnoise(w * vec2<f32>(5.6, 2.8) + vec2<f32>(0.5, 13.0)) - 0.5) * 0.24 * detail;
            // wild flowers gather in the lusher ground
            let speck = hash2(vec2<i32>(floor(w * 3.1)));
            let bloom = smoothstep(0.52, 0.66, glade) * (1.0 - smoothstep(0.50, 0.70, field)) * detail;
            if (kind == 1 && speck > 0.965 && i32(g.look.x + 0.5) >= 2) {
                let petal = mix(vec3<f32>(0.96, 0.90, 0.46), vec3<f32>(0.95, 0.95, 0.90), step(0.985, speck));
                grass = mix(grass, petal, bloom * 0.8);
            }
        }
        // Bare soil shows through on steep banks and disturbed slopes.
        let worn = smoothstep(0.12, 0.48, slope) * smoothstep(0.38, 0.72, 0.6 * field + 0.4 * glade);
        grass = mix(grass, vec3<f32>(0.45, 0.38, 0.25) * (0.85 + 0.30 * meadow), worn * 0.77);
        var cut = 1.0;
        if (kind == 4) {
            cut += 0.05 * (1.0 - smoothstep(0.3, 2.8, footprint)) * sin((w.x + w.y * 0.22) * 0.9);
        }
        return grass * cut * (0.90 + 0.17 * meadow + grain);
    }
    let near_d = dist < 140.0;
    let big = vnoise(w / 38.0);
    var n = mix(big, vnoise(w / 11.0), 0.4);
    let grain = (1.0 - smoothstep(0.6, 2.4, footprint)) * 0.2;
    if (grain > 0.0) {
        n += (vnoise(w / 3.6 + vec2<f32>(5.0, 9.0)) - big) * grain;
    }
    var k = mix(0.955, 1.05, smoothstep(0.34, 0.66, n));
    if (kind == 2) {
        // crop rows: rows run one way per field colour, a broad band of tone per row
        let alongx = (u32(base.r * 255.0 + 0.5) & 1u) == 0u;
        let u = select(w.x, w.y, alongx);
        let row = fract(u / 1.6);
        if (dist < 260.0) {
            // close up the rows are real ridges (cover.rs); only a faint tone remains here
            if (row < 0.4) {
                k = k * 0.97;
            }
        } else {
            // far: wider bands, still readable
            let rowf = fract(u / 6.4);
            if (rowf < 0.4) {
                k = k * 0.95;
            }
        }
        let base_crop = mix(vec3<f32>(0.48, 0.49, 0.32), vec3<f32>(0.60, 0.53, 0.33),
            smoothstep(0.28, 0.78, vnoise(w / 65.0)));
        return mix(c, base_crop, 0.38) * k;
    }
    if (kind == 3) {
        // sand ripples: wavy lines
        let rp = sin((w.x * 0.9 + w.y * 0.5) * 1.3 + vnoise(w / 4.0) * 6.0);
        if (rp > 0.72) {
            k = k * 1.05;
        } else if (rp < -0.8) {
            k = k * 0.95;
        }
        c = c * k;
        if (near_d && hash2(vec2<i32>(floor(w / 0.8))) > 0.97) {
            c = c * 0.9;
        }
        return c;
    }
    // bare earth, gravel: pebbles
    c = c * k;
    if (near_d) {
        let ph = hash2(vec2<i32>(floor(w / 0.6)));
        if (ph > 0.9) {
            c = c * 0.88;
        } else if (ph < 0.06) {
            c = c * 1.1;
        }
    }
    return c;
}

// Water kinds from the marker colours: 1 open water, 2 pond, 3 far shallows, 4 near shallows, 5 foam.
fn water_kind(c: vec3<f32>) -> i32 {
    if (near(c, 66.0, 132.0, 200.0)) { return 1; }
    if (near(c, 84.0, 150.0, 212.0)) { return 2; }
    if (near(c, 60.0, 120.0, 188.0)) { return 3; }
    if (near(c, 54.0, 108.0, 176.0)) { return 4; }
    if (near(c, 244.0, 250.0, 254.0)) { return 5; }
    return 0;
}

// Two wave bands follow the wind in world space. Filter the shorter band as it
// falls below a pixel so moving water stays steady at town-scale zoom.
fn storm_cell(xy: vec2<f32>) -> f32 {
    let p = xy - cloud_drift();
    let front = vnoise(p * 0.006);
    let squall = vnoise(p * 0.021 + vec2<f32>(17.0, 4.0));
    return smoothstep(0.21, 0.83, front * 0.76 + squall * 0.24);
}

fn flash_at(world: vec3<f32>) -> f32 {
    let d = (world.xy - g.lightning.xy) * 0.004;
    return g.lightning.z / (1.0 + dot(d, d));
}

// The derivative of the same smoothly interpolated noise used for terrain.
fn wave_gradient(p: vec2<f32>) -> vec2<f32> {
    let i = vec2<i32>(floor(p));
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash2(i);
    let b = hash2(i + vec2<i32>(1, 0));
    let c = hash2(i + vec2<i32>(0, 1));
    let d = hash2(i + vec2<i32>(1, 1));
    return 6.0 * f * (1.0 - f) * vec2<f32>(mix(b - a, d - c, u.y), mix(c - a, d - b, u.x));
}

fn wave_normal(w: vec2<f32>, px: f32, pond: bool) -> vec3<f32> {
    let velocity = g.wx.zw;
    let gust = min(length(velocity) / 13.0, 1.0);
    let drift = velocity * 0.14 + vec2<f32>(0.88, 0.44);
    let along = normalize(select(drift, vec2<f32>(0.88, 0.44), dot(drift, drift) < 0.001));
    let side = vec2<f32>(-along.y, along.x);
    let t = g.screen.w;
    let local = vec2<f32>(dot(w, along), dot(w, side));
    let swell = wave_gradient((local - vec2<f32>(t * (1.5 + gust * 2.3), t * 0.4))
        * vec2<f32>(0.105, 0.042));
    let broad = 1.0 - smoothstep(2.0, 7.5, px);
    let fine = 1.0 - smoothstep(0.35, 2.0, px);
    var slope = vec2<f32>(0.18, 0.10) * swell * broad;
    if (fine > 0.0) {
        let cross = vec2<f32>(local.x * 0.62 + local.y * 0.38, local.y * 0.73 - local.x * 0.27);
        let ripples = wave_gradient(cross * 0.65 - vec2<f32>(t * 0.91, t * 0.57));
        slope += ripples * 0.10 * fine;
    }
    let scale = mix(0.44, 1.0, gust) * select(1.0, 0.57, pond);
    return normalize(vec3<f32>(-(along * slope.x + side * slope.y) * scale, 1.0));
}

fn sky_radiance(ray: vec3<f32>) -> vec3<f32> {
    // Analytical Rayleigh + Mie sky scattering in linear HDR light.
    let z = clamp(ray.z, -0.05, 1.0);
    let horizon = pow(1.0 - clamp(z, 0.0, 1.0), 2.4);
    let day = smoothstep(-0.10, 0.32, g.sun.z);
    let twilight = smoothstep(-0.16, 0.08, g.sun.z) * (1.0 - smoothstep(0.08, 0.42, g.sun.z));
    let cos_theta = dot(normalize(ray), g.sun.xyz);
    let mie = hg_phase(cos_theta, 0.72) * 0.22 + pow(max(0.0, cos_theta), 10.0) * 0.18;

    let zenith_day = vec3<f32>(0.045, 0.175, 0.56);
    let horizon_day = vec3<f32>(0.34, 0.56, 0.84);
    let rayleigh = mix(zenith_day, horizon_day, horizon);

    let zenith_night = vec3<f32>(0.008, 0.017, 0.042);
    let horizon_night = vec3<f32>(0.024, 0.038, 0.078);
    // Warm downtown skyglow near the horizon on clear nights.
    let night_glow = vec3<f32>(0.038, 0.024, 0.012) * horizon * clamp(g.look.w, 0.0, 1.0);
    let night = mix(zenith_night, horizon_night, horizon) + night_glow;

    let sunset_tint = vec3<f32>(1.15, 0.42, 0.11) * twilight * (0.28 + 1.15 * horizon)
        * (0.35 + 1.2 * max(0.0, cos_theta) * max(0.0, cos_theta));
    var clear = mix(night, rayleigh, day) + sunset_tint + vec3<f32>(1.0, 0.84, 0.62) * mie * day * (0.35 + 0.65 * horizon);

    let overcast_sky = mix(
        vec3<f32>(0.014, 0.022, 0.038),
        mix(vec3<f32>(0.24, 0.30, 0.37), vec3<f32>(0.36, 0.42, 0.48), horizon),
        day,
    ) * (1.0 - 0.28 * g.weather_flow.z);
    if (g.hdr_clouds.w < 0.5) {
        let simple = mix(vec3<f32>(0.02, 0.04, 0.08), vec3<f32>(0.28, 0.44, 0.64), day);
        return mix(simple, overcast_sky, g.shade.w * 0.65);
    }
    return mix(clear, overcast_sky, g.shade.w * 0.72);
}

fn starfield(dir: vec3<f32>) -> f32 {
    if (dir.z <= 0.06) {
        return 0.0;
    }
    let uv = dir.xy / (dir.z + 0.28) * 145.0;
    let cell = vec2<i32>(floor(uv));
    let f = fract(uv) - 0.5;
    let rnd = hash2(cell);
    let twinkle = 0.72 + 0.28 * sin(g.screen.w * (1.1 + rnd * 2.5) + rnd * 31.4);
    let bright = step(0.991, rnd) * (1.0 - smoothstep(0.06, 0.24, length(f))) * twinkle;
    return bright * smoothstep(0.06, 0.35, dir.z);
}

fn probe_face(origin: vec3<f32>, face: i32) -> vec4<f32> {
    let cell = clamp(origin.xy * g.terrain.z * 16.0 - 0.5, vec2<f32>(0.0), vec2<f32>(15.0));
    let base = vec2<i32>(floor(cell));
    let f = fract(cell);
    let next = min(base + vec2<i32>(1), vec2<i32>(15));
    let north = mix(textureLoad(reflection_probes, vec2<i32>(base.x * 6 + face, base.y), 0),
        textureLoad(reflection_probes, vec2<i32>(next.x * 6 + face, base.y), 0), f.x);
    let south = mix(textureLoad(reflection_probes, vec2<i32>(base.x * 6 + face, next.y), 0),
        textureLoad(reflection_probes, vec2<i32>(next.x * 6 + face, next.y), 0), f.x);
    return mix(north, south, f.y);
}

fn nearby_radiance(origin: vec3<f32>, ray: vec3<f32>) -> vec3<f32> {
    let sky = sky_radiance(ray);
    if (g.resolve.w < 0.5) {
        return sky;
    }
    let weight = ray * ray;
    let x = probe_face(origin, select(1, 0, ray.x >= 0.0));
    let y = probe_face(origin, select(3, 2, ray.y >= 0.0));
    let z = probe_face(origin, select(5, 4, ray.z >= 0.0));
    let local_tone = srgb_to_linear(mix(g.tone.rgb, vec3<f32>(1.0), 0.18));
    let rx = srgb_to_linear(x.rgb) * (weight.x * x.a);
    let ry = srgb_to_linear(y.rgb) * (weight.y * y.a);
    let rz = srgb_to_linear(z.rgb) * (weight.z * z.a);
    let reflected = rx + ry + rz;
    let coverage = dot(weight, vec3<f32>(x.a, y.a, z.a));
    return sky * (1.0 - coverage) + reflected * local_tone;
}

fn water_colour(kind: i32, world: vec3<f32>, px: f32, normal: vec3<f32>) -> vec3<f32> {
    let water_depth = max(0.0, world.z - terrain_height(world.xy));
    let shore = kind >= 3;
    let pond = kind == 2;
    let bottom = vec3<f32>(0.30, 0.60, 0.54);
    let deep = select(vec3<f32>(0.055, 0.23, 0.34), vec3<f32>(0.09, 0.31, 0.33), pond);
    let depth = max(water_depth, select(6.0, 0.3, shore));
    let transmitted = exp(-depth * select(0.32, 0.53, pond));
    let base = mix(deep, bottom, transmitted);
    let eye = normalize(g.eye.xyz - world);
    let ray = reflect(-eye, normal);
    let sky = linear_to_srgb(clamp(nearby_radiance(world, ray), vec3<f32>(0.0), vec3<f32>(1.6)));
    let facing = max(0.0, dot(normal, eye));
    let fresnel = 0.055 + 0.945 * pow(1.0 - facing, 5.0);
    let half_ray = normalize(eye + g.sun.xyz);
    let spec = pow(max(0.0, dot(half_ray, normal)), mix(117.0, 54.0, g.shade.w));
    let t_glint = g.screen.w;
    let glint_n = vnoise(world.xy * 0.55 + vec2<f32>(t_glint * 0.65, -t_glint * 0.42));
    let glint = 0.78 + 0.48 * smoothstep(0.52, 0.92, glint_n) * (1.0 - smoothstep(0.6, 2.5, px));
    let sparkle = spec * glint * (0.27 + 0.58 * (1.0 - g.shade.w)) * lit(world, normal);
    var result = mix(base, sky, fresnel) + vec3<f32>(1.0, 0.88, 0.68) * sparkle;
    if (shore) {
        let t = g.screen.w;
        let fine = 1.0 - smoothstep(0.5, 2.0, px);
        var foam = vnoise(world.xy * 0.066 + vec2<f32>(t * 0.11, -t * 0.07));
        if (fine > 0.0) {
            foam = mix(foam, vnoise(world.xy * 0.43 + vec2<f32>(t * 0.22, -t * 0.14)), fine);
        }
        let bank = select((1.0 - smoothstep(0.28, 1.4, water_depth)) * 0.38, 0.90, kind == 5);
        let crest = smoothstep(0.36, 0.70, foam) * (0.62 + 0.38 * fine);
        result = mix(result, vec3<f32>(0.83, 0.91, 0.93), bank * crest);
    }
    return min(result, vec3<f32>(1.2));
}

// Layer vegetation cover and patches of exposed soil across a real slope.
fn grass_soil(colour: vec3<f32>, world: vec3<f32>, normal: vec3<f32>, px: f32) -> vec3<f32> {
    let slope = 1.0 - clamp(normal.z, 0.0, 1.0);
    let hill = smoothstep(0.003, 0.12, slope);
    let fields_lo = vnoise(world.xy * vec2<f32>(0.010, 0.014) + vec2<f32>(2.0, 7.0));
    let fields_mid = vnoise(world.xy * 0.032 + vec2<f32>(11.3, 4.7));
    let fields = fields_lo * 0.68 + fields_mid * 0.32;
    let detail = 1.0 - smoothstep(0.75, 4.0, px);
    var sward = 0.5;
    if (detail > 0.0) {
        // Bands of thin turf follow the contour, with patches of denser grass between them.
        let band = world.xy * 0.052 + vec2<f32>(world.z * 0.24, world.z * 0.15);
        sward = mix(0.5, vnoise(band), detail);
    }
    let hollow = mix(vec3<f32>(0.68, 0.95, 0.80), vec3<f32>(1.16, 1.05, 0.72),
        smoothstep(0.18, 0.80, fields));
    let meadow = colour * mix(vec3<f32>(1.0), hollow, 0.68 + 0.32 * hill)
        * (0.89 + 0.24 * sward);
    let exposure = smoothstep(0.54, 0.86, fields * 0.56 + sward * 0.30 + hill * 0.35);
    let bare = exposure * (0.08 + 0.72 * hill) * (1.0 - g.wx.x);
    let rock_tone = mix(vec3<f32>(0.46, 0.35, 0.24), vec3<f32>(0.53, 0.50, 0.45),
        smoothstep(0.05, 0.24, slope));
    let soil = rock_tone * (0.90 + 0.20 * fields_mid) * (1.0 - g.wx.y * 0.32);
    return mix(meadow, soil, bare);
}

fn is_green(c: vec3<f32>) -> bool {
    return c.g > c.b + 0.08 && c.g > c.r - 0.06;
}

fn season_ground(c: vec3<f32>, season: i32) -> vec3<f32> {
    if (season == 1) { return vec3<f32>(c.r * 1.25 + 0.04, c.g * 0.82, c.b * 0.7); }
    if (season == 2) { return vec3<f32>(c.r * 1.06 + 0.02, c.g * 1.04 + 0.02, c.b * 1.05 + 0.03); }
    if (season == 3) { return vec3<f32>(c.r * 0.9, c.g * 0.96, c.b * 0.88); }
    return c;
}

// Leaf colour for spring (some trees in blossom) and summer (deeper green).
fn season_leaf(dark: bool, season: i32) -> vec3<f32> {
    if (season == 2) {

        if (dark) { return vec3<f32>(92.0, 158.0, 74.0) / 255.0; }
        return vec3<f32>(116.0, 180.0, 86.0) / 255.0;
    }
    if (dark) { return vec3<f32>(50.0, 112.0, 52.0) / 255.0; }
    return vec3<f32>(64.0, 134.0, 58.0) / 255.0;
}


// Use broad mineral beds at every scale and add the seams and chipped faces only
// while their projected size is resolvable. This holds the formation's silhouette
// and colour together when it occupies only a few pixels.
fn terrain_look(world: vec3<f32>, n: vec3<f32>, dx: vec3<f32>, dy: vec3<f32>, base: vec3<f32>) -> vec3<f32> {
    let w = world.xy;
    let z = world.z;
    let pixel = sqrt(max(dot(dx, dx), dot(dy, dy)));
    let broad = vnoise(w / 90.0);
    let slope = length(n.xy) / max(n.z, 0.04);
    let exposure = smoothstep(0.39, 0.98, slope + (broad - 0.5) * 0.15);
    let forest_s = g.rock[7].y;
    let tree_line = g.rock[5].y + (broad - 0.5) * 70.0;
    let snow_line = g.rock[5].x - g.wx.x * g.rock[6].w + (broad - 0.5) * 50.0;
    let snow = smoothstep(snow_line - 6.0, snow_line + 8.0, z)
        * (1.0 - smoothstep(0.61, 1.2, slope));
    if (snow >= 0.995) {
        return g.rock[6].rgb;
    }

    var low = base;
    if (g.rock[7].z > 0.5) {
        // Wind-combed dune sheets in the desert, or patches of exposed coast sand.
        // Vertex colour still carries the beach-to-shelf and plain-to-cap boundaries.
        let along = vec2<f32>(w.x + w.y * 0.42, w.y - w.x * 0.25);
        let sand = vnoise(along / vec2<f32>(68.0, 27.0) + broad * 1.9);
        low *= 0.91 + 0.10 * broad + 0.07 * sand;
        let ripples = (1.0 - smoothstep(0.20, 0.71, pixel)) * (1.0 - exposure);
        if (ripples > 0.0) {
            let crest = sin(along.y * 3.0 + sand * 7.0);
            low *= 1.0 + 0.045 * crest * ripples;
        }
    } else if (forest_s > 0.0) {
        let canopy = (1.0 - smoothstep(tree_line - 35.0, tree_line + 18.0, z))
            * smoothstep(0.06, 0.24, slope) * (1.0 - smoothstep(forest_s - 0.55, forest_s, slope));
        let trees = mix(vec3<f32>(0.195, 0.393, 0.215), vec3<f32>(0.285, 0.501, 0.288), broad);
        low = mix(low, trees, canopy * 0.72);
        low = mix(low, g.rock[4].rgb, smoothstep(tree_line, tree_line + 150.0, z) * 0.64);
    }
    if (exposure <= 0.0) {
        return mix(low, g.rock[6].rgb, snow);
    }

    let vein = vnoise(w / 74.0 + vec2<f32>(z / 40.0, -z / 71.0));
    var rock = mix(g.rock[0].rgb, g.rock[3].rgb, smoothstep(0.12, 0.91, vein));
    if (g.rock[7].x < 0.5) {
        let tilt = vec3<f32>(0.061, 0.035, 1.0);
        let band = max(2.0, g.rock[5].z);
        let layer = (dot(world, tilt) + (broad - 0.5) * 19.0) / band;
        let bed = smoothstep(-0.58, 0.62, sin(layer * 1.7 + vein * 2.2));
        rock = mix(rock, mix(g.rock[2].rgb, g.rock[1].rgb, bed), 0.68);
        let layer_pixel = (abs(dot(dx, tilt)) + abs(dot(dy, tilt))) / band;
        let seam_weight = 1.0 - smoothstep(0.05, 0.28, layer_pixel);
        let seam = 1.0 - smoothstep(0.045, 0.16, abs(fract(layer + 0.5) - 0.5));
        rock *= 1.0 - seam * seam_weight * g.rock[7].w * (0.20 + vein * 0.36);
    }
    let detail = 1.0 - smoothstep(0.5, 4.0, pixel);
    if (detail > 0.0) {
        // Project chipped seams from two fixed world axes. Crossfade on diagonals
        // so the pattern does not turn or stretch with the smoothed normal.
        let axes = n.xy * n.xy;
        let projection = smoothstep(0.18, 0.82, axes.x / max(0.001, axes.x + axes.y));
        var chip = 0.0;
        if (projection < 1.0) {
            chip += (1.0 - projection) * vnoise(vec2<f32>(w.x / 7.2, z / 4.6));
        }
        if (projection > 0.0) {
            chip += projection * vnoise(vec2<f32>(w.y / 7.2, z / 4.6) + vec2<f32>(8.3, 2.7));
        }
        rock *= 1.0 + (chip - 0.5) * (0.26 * detail);
    }
    let scree = g.rock[4].rgb * (0.92 + broad * 0.17);
    let exposed = mix(low, scree, exposure * (1.0 - exposure) * 1.42);
    return mix(mix(exposed, rock, exposure), g.rock[6].rgb, snow);
}

// World-space phase offsets spread activity across blocks. Each polygon also
// has a stable room anchor, independent of outline IDs assigned during rebuilds.
// A room's own roll, 0 to 1, from where it is: picks whether its light is on and what colour.
fn room_roll(anchor: vec3<f32>) -> f32 {
    let quantized = vec3<i32>(floor(anchor * 16.0 + 0.5));
    let room = hash_u(bitcast<u32>(quantized.x) ^ (bitcast<u32>(quantized.y) * 165557u)
        ^ (bitcast<u32>(quantized.z) * 224171u));
    return f32(room % 1000u) / 1000.0;
}

// The colour of a lit room: tungsten, warm white, cool white and now and then a screen's blue.
fn window_colour(roll: f32) -> vec3<f32> {
    let r = fract(roll * 7.31 + 0.37);
    var c = vec3<f32>(1.0, 0.64, 0.28);
    c = mix(c, vec3<f32>(1.0, 0.78, 0.48), smoothstep(0.22, 0.34, r));
    c = mix(c, vec3<f32>(1.0, 0.89, 0.70), smoothstep(0.48, 0.60, r));
    c = mix(c, vec3<f32>(0.88, 0.94, 1.0), smoothstep(0.74, 0.82, r));
    c = mix(c, vec3<f32>(0.54, 0.76, 1.0), smoothstep(0.92, 0.96, r));
    return c;
}

fn window_glow(anchor: vec3<f32>, shop: bool, office: bool) -> f32 {
    let block = vnoise(anchor.xy / 145.0);
    let choice = room_roll(anchor);
    // a third to two thirds of the windows are lit once the evening is in, block by block
    // offices keep 15 to 35 percent of their windows lit, homes 30 to 60, shopfronts a little more
    let share = select(mix(0.30, 0.60, block), mix(0.15, 0.35, block), office) + select(0.0, 0.08, shop);
    let schedule = clamp(g.tone.w / 0.75, 0.0, 1.0);
    // Individual rooms fade over several simulation minutes rather than crossing a binary cutoff.
    let awake = smoothstep(choice - 0.035, choice + 0.035, share * schedule);
    let brightness = 0.50 + 0.50 * fract(choice * 13.7);
    return awake * brightness * smoothstep(0.015, 0.18, g.tone.w);
}

fn night_illumination(world: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    var light = vec3<f32>(0.0);
    let cell = vec2<i32>(floor(world.xy / 24.0) - g.local_lights.xy);
    if (any(cell < vec2<i32>(0)) || any(cell >= vec2<i32>(32))) {
        return light;
    }
    for (var i = 0; i < 6; i++) {
        let x = (cell.x * 6 + i) * 2;
        let source = textureLoad(lights_tex, vec2<i32>(x, cell.y), 0);
        if (source.w <= 0.0) {
            continue;
        }
        let beam = textureLoad(lights_tex, vec2<i32>(x + 1, cell.y), 0).xyz;
        let d = source.xyz - world;
        let distance2 = dot(d, d);
        if (distance2 >= beam.z * beam.z) {
            continue;
        }
        let to_light = d * inverseSqrt(max(distance2, 0.05));
        let aimed = dot(beam.xy, beam.xy) > 0.5;
        let axis = select(vec3<f32>(0.0, 0.0, -1.0), normalize(vec3<f32>(beam.xy, -0.16)), aimed);
        let cosine = dot(axis, -to_light);
        let cone = select(smoothstep(0.1, 0.62, cosine), smoothstep(0.68, 0.96, cosine), aimed);
        let angle = max(0.0, dot(normal, to_light));
        let reach = 1.0 - smoothstep(0.36, 1.0, sqrt(distance2) / beam.z);
        let intensity = source.w * cone * angle * reach / (distance2 + 7.0);
        let tint = select(vec3<f32>(1.0, 0.75, 0.43), vec3<f32>(0.74, 0.83, 1.0), aimed);
        light += tint * intensity;
    }
    return light * g.local_lights.z * 2.1;
}

fn road_weather_decals(w: vec2<f32>, footprint: f32) -> f32 {
    let grid = w / 11.0;
    let cell = vec2<i32>(floor(grid));
    let seed = hash2(cell);
    let offset = vec2<f32>(hash2(cell + vec2<i32>(3, 12)), hash2(cell + vec2<i32>(30, 5))) * 0.56 + 0.22;
    let p = (fract(grid) - offset) * 11.0;
    let spun = vec2<f32>(p.x + 0.41 * p.y, p.y - 0.41 * p.x);
    let repair = 1.0 - smoothstep(0.79, 1.05, length(spun * vec2<f32>(0.70, 1.3)));
    let wet = smoothstep(0.18, 0.85, g.wx.y);
    let stain = (1.0 - smoothstep(0.41, 0.82, length(spun * vec2<f32>(0.54, 0.92)))) * wet;
    let distance_fade = 1.0 - smoothstep(0.34, 0.81, footprint);
    return 1.0 - (repair * select(0.0, 0.13, seed > 0.72) + stain * 0.12) * distance_fade;
}

// Surface studies in world metres. Filter the grain and seams against the pixel footprint.
fn textured_surface(col: vec3<f32>, base: vec3<f32>, world: vec3<f32>, normal: vec3<f32>, px: f32, cel: bool, object: bool) -> vec3<f32> {
    let w = world.xy;
    let aggregate = 1.0 - smoothstep(0.09, 0.28, px);
    if (near(base, 108.0, 108.0, 120.0)) {
        let repair = vnoise(w * 0.34);
        let dust = vnoise(w * 0.95 + vec2<f32>(19.0, 7.0));
        let specks = hash2(vec2<i32>(floor(w * 7.0))) - 0.5;
        // old repairs: now and then a squared-off patch of newer, darker asphalt
        let slab = w / vec2<f32>(11.0, 7.0);
        let slab_id = vec2<i32>(floor(slab));
        let slab_roll = hash2(slab_id + vec2<i32>(91, 13));
        let inset = abs(fract(slab) - 0.5);
        let mend = step(0.83, slab_roll) * (1.0 - smoothstep(0.26, 0.29, max(inset.x, inset.y)))
            * (1.0 - smoothstep(0.3, 1.2, px));
        var paved = col * vec3<f32>(0.80, 0.80, 0.76)
            * (0.95 + 0.05 * repair + 0.06 * dust + 0.20 * specks * aggregate - 0.06 * mend);
        if (g.wx.y > 0.05) {
            let pool = vnoise(w * 0.54) * 0.7 + vnoise(w * 1.32) * 0.3;
            let puddle = smoothstep(0.77 - 0.15 * g.wx.y, 0.84 - 0.15 * g.wx.y, pool) * g.wx.y;
            let eye = normalize(g.eye.xyz - world);
            let reflected = reflect(-eye, normal);
            let sheen = 0.18 + 0.68 * pow(1.0 - max(0.0, dot(eye, normal)), 3.0);
            let broken_sky = nearby_radiance(world, reflected) * sheen;
            let fine = w * 1.9;
            let tile = vec2<i32>(floor(fine));
            let offset = vec2<f32>(hash2(tile), hash2(tile + vec2<i32>(17, 31))) * 0.5 + 0.25;
            let life = fract(g.screen.w * 1.65 + hash2(tile + vec2<i32>(31, 7)));
            let radius = length(fract(fine) - offset);
            let ring = 1.0 - smoothstep(0.025, 0.105, abs(radius - (0.06 + 0.38 * life)));
            let ripple = ring * (1.0 - life) * g.precipitation.x;
            paved = mix(paved, broken_sky * (1.0 + ripple * 0.47), puddle * (0.50 + 0.16 * dust));
        }
        return paved * road_weather_decals(w, px);
    }
    if (near(base, 194.0, 190.0, 182.0) || near(base, 206.0, 202.0, 194.0)) {
        let cell = w / vec2<f32>(1.8, 0.95);
        let in_tile = fract(cell);
        let seam = 1.0 - smoothstep(0.01, 0.10,
            min(min(in_tile.x, 1.0 - in_tile.x), min(in_tile.y, 1.0 - in_tile.y)));
        let variation = hash2(vec2<i32>(floor(cell))) - 0.5;
        let fade = 1.0 - smoothstep(0.2, 0.62, px);
        let stone = vec3<f32>(0.76, 0.73, 0.68) * (1.0 - 0.22 * g.wx.y);
        var paving = stone * (0.97 + 0.08 * vnoise(w * 0.32) + fade * (0.11 * variation - 0.22 * seam));
        return paving;
    }
    if (near(base, 124.0, 120.0, 114.0) || near(base, 198.0, 194.0, 186.0) || is_sidewalk(base)) {
        let grains = hash2(vec2<i32>(floor(w * 6.0)));
        return col * (0.92 + 0.14 * vnoise(w * 1.2) + (grains - 0.5) * 0.24 * aggregate);
    }
    if (near(base, 83.0, 69.0, 58.0)) {
        return col * (0.89 + 0.22 * vnoise(w * vec2<f32>(5.0, 1.4)));
    }
    if (!object || !cel || px > 0.49) {
        return col;
    }
    var col_weather = 1.0;
    let fade = 1.0 - smoothstep(0.15, 0.49, px);
    if (normal.z > 0.95 && !is_green(base) && base.r + base.g + base.b < 2.5) {
        // a flat roof: gravel, the seams of the roofing sheets and old water stains
        let sheet = w / 3.4;
        let edge = min(min(fract(sheet.x), 1.0 - fract(sheet.x)), min(fract(sheet.y), 1.0 - fract(sheet.y)));
        let seam = 1.0 - smoothstep(0.0, 0.035, edge);
        let stain = vnoise(w * 0.21 + vec2<f32>(7.0, 3.0));
        let gravel = hash2(vec2<i32>(floor(w * 5.0))) - 0.5;
        return col * (1.0 + fade * (0.10 * (stain - 0.5) + 0.12 * gravel * aggregate - 0.13 * seam));
    }
    if (abs(normal.z) < 0.12) {
        // walls weather: faint streaks run down them and the foot of the wall is darker
        let run = dot(w, vec2<f32>(-normal.y, normal.x));
        let streak = vnoise(vec2<f32>(run * 1.3, world.z * 0.11));
        col_weather = 1.0 + fade * (0.05 * (streak - 0.5));
    }
    if (abs(normal.z) < 0.08 && base.r - base.g > 0.11 && base.g - base.b > 0.03
        && base.r < 0.83 && base.g < 0.65) {
        let along = dot(w, vec2<f32>(-normal.y, normal.x));
        let course = world.z / 0.42;
        let block = along / 0.86 + 0.5 * (floor(course) % 2.0);
        let edge = min(min(fract(course), 1.0 - fract(course)), min(fract(block), 1.0 - fract(block)));
        let mortar = 1.0 - smoothstep(0.02, 0.13, edge);
        let kiln = hash2(vec2<i32>(i32(floor(block)), i32(floor(course))));
        return mix(col * (1.0 + (kiln - 0.5) * 0.23 * fade), vec3<f32>(0.64, 0.59, 0.52), mortar * fade * 0.4) * col_weather;
    }
    if (normal.z > 0.42 && normal.z < 0.94 && !is_green(base)) {
        let run = normalize(normal.xy);
        let row = dot(w, run) / 0.52;
        let seam = 1.0 - smoothstep(0.0, 0.16, fract(row));
        let tile = vec2<i32>(i32(floor(dot(w, vec2<f32>(-run.y, run.x)) * 1.8 + 0.5 * floor(row))), i32(floor(row)));
        return col * (1.0 + fade * ((hash2(tile) - 0.5) * 0.22 - seam * 0.24));
    }
    return col * col_weather;
}

// Window glass: a dark room behind, a band of sky light across the upper pane, a diagonal
// glare and a shadow under the head of the opening. `pane` is 0 to 1 across and up the window.
fn glass_look(base: vec3<f32>, pane: vec2<f32>, seed: f32, world: vec3<f32>, n: vec3<f32>, px: f32, neutral: f32) -> vec3<f32> {
    let day = smoothstep(-0.05, 0.3, g.sun.z);
    let eye = normalize(g.eye.xyz - world);
    let grazing = pow(1.0 - max(0.0, dot(eye, n)), 2.0);
    var sky = sky_radiance(normalize(vec3<f32>(n.xy, 0.55)));
    sky = mix(sky, vec3<f32>(dot(sky, vec3<f32>(0.3, 0.59, 0.11))) * vec3<f32>(1.0, 0.98, 0.95), 0.6 * neutral);
    let room = base * mix(vec3<f32>(0.34, 0.40, 0.50), vec3<f32>(0.40, 0.40, 0.41), neutral);
    // some panes have blinds drawn part of the way down
    let blind = step(0.72, seed) * (1.0 - smoothstep(0.45 + 0.4 * fract(seed * 7.3), 0.5 + 0.4 * fract(seed * 7.3), 1.0 - pane.y));
    let sharp = 1.0 - smoothstep(0.25, 0.9, px);
    let floor_depth = 0.82 + 0.28 * fract(seed * 11.7);
    var col = mix(room * floor_depth, sky * (0.78 + 0.34 * seed), (0.36 + 0.54 * grazing) * smoothstep(0.12, 0.94, pane.y));
    col = mix(col, vec3<f32>(0.86, 0.84, 0.78) * (0.55 + 0.35 * day), blind * 0.8 * sharp);
    let band = pane.x * 0.9 + pane.y - 0.55 - 0.5 * seed;
    let glare = (1.0 - smoothstep(0.0, 0.13, abs(band))) + 0.5 * (1.0 - smoothstep(0.0, 0.05, abs(band - 0.26)));
    col += vec3<f32>(0.28, 0.31, 0.34) * 0.65 * glare * day * sharp * (0.45 + 0.55 * max(0.0, dot(n.xy, g.sun.xy)));
    // the head of the opening shades the top of the glass
    col *= 1.0 - 0.30 * smoothstep(0.84, 0.98, pane.y) * sharp;
    return mix(base * mix(vec3<f32>(0.62, 0.70, 0.80), vec3<f32>(0.70, 0.71, 0.72), neutral), col, 0.35 + 0.65 * sharp);
}

// Finish codes come from Obj::Finish. These materials are projected in metres
// so masonry and windows keep their scale across camera movement.
fn dressed_surface(col: vec3<f32>, finish: u32, world: vec3<f32>, anchor: vec3<f32>,
    normal: vec3<f32>, px: f32) -> vec3<f32> {
    if (px >= 0.5) { return col; }
    let roof = finish >= 247u && finish <= 249u;
    let offset = world - anchor;
    let tangent = normalize(vec2<f32>(-normal.y, normal.x) + vec2<f32>(0.00001, 0.0));
    let wall = vec2<f32>(dot(offset.xy, tangent), offset.z);
    let uv = select(wall, offset.xy, roof);
    let fade = 1.0 - smoothstep(0.10, 0.5, px);
    let mottling = vnoise(uv * 0.76 + anchor.xy * 0.17);
    var pattern = 0.91 + 0.15 * mottling;
    if (finish == 240u || finish == 247u) {
        let batten = select(uv.y / 0.22, uv.x / 0.58, roof);
        let seam = 1.0 - smoothstep(0.02, 0.12, fract(batten));
        pattern -= seam * 0.20 * (1.0 - smoothstep(0.05, 0.26, px));
    } else if (finish == 241u || finish == 248u) {
        let scale = select(vec2<f32>(0.50, 0.25), vec2<f32>(0.37, 0.24), roof);
        let row = uv.y / scale.y;
        let block = vec2<f32>(uv.x / scale.x + 0.5 * (floor(row) % 2.0), row);
        let f = fract(block);
        let edge = min(min(f.x, 1.0 - f.x), min(f.y, 1.0 - f.y));
        let mortar = (1.0 - smoothstep(0.013, 0.10, edge)) * (1.0 - smoothstep(0.05, 0.26, px));
        let piece = hash2(vec2<i32>(floor(block))) - 0.5;
        pattern = pattern * (1.0 + piece * 0.22) - mortar * 0.19;
    } else if (finish == 249u) {
        let seam = 1.0 - smoothstep(0.01, 0.075, fract(uv.y / 2.1));
        pattern -= seam * 0.16;
    }
    return col * mix(1.0, pattern, fade);
}

struct FacadeLook {
    colour: vec3<f32>,
    glass: f32,
    glow: f32,
    roll: f32,
};

fn facing_facade(col: vec3<f32>, finish: u32, world: vec3<f32>, anchor: vec3<f32>,
    normal: vec3<f32>, px: f32) -> FacadeLook {
    let warm = finish == 244u || finish == 246u;
    let dark = finish == 251u;
    let glass_base = mix(select(select(vec3<f32>(0.22, 0.35, 0.45), vec3<f32>(0.20, 0.22, 0.24), warm), vec3<f32>(0.13, 0.15, 0.18), dark), col, 0.42);
    let detail = 1.0 - smoothstep(0.34, 0.9, px);
    let average = mix(col, glass_base, select(0.45, 0.26, warm));
    if (detail <= 0.0) {
        return FacadeLook(average, 0.0, 0.0, 0.0);
    }
    let tangent = vec2<f32>(-normal.y, normal.x);
    let offset = world - anchor;
    let storey = select(3.5, 3.9, finish == 244u);
    let ribbon = finish == 250u;
    let balcony = finish == 245u;
    let spacing = select(select(2.55, 2.05, ribbon || finish == 244u), 3.15, finish == 246u || balcony);
    let uv = vec2<f32>(dot(offset.xy, tangent) / spacing, offset.z / storey);
    let cell = floor(uv);
    let part = fract(uv);
    // the frames and piers between windows thin out at night so the material still shows
    let night = clamp(g.look.w * 1.25, 0.0, 1.0);
    let reveal = select(select(0.10, 0.22, warm || balcony), 0.048, ribbon) * (1.0 - 0.75 * night);
    let border = max(0.014, px / spacing * 0.36);
    let jamb = min(part.x, 1.0 - part.x);
    let sill = select(select(0.15, 0.31, ribbon), 0.37, balcony) * (1.0 - 0.45 * night);
    let head = mix(select(0.93, 0.83, ribbon || balcony), 0.975, 0.7 * night);
    let glazing = smoothstep(reveal - border, reveal + border, jamb)
        * smoothstep(sill - border, sill + border, part.y)
        * (1.0 - smoothstep(head - border, head + border, part.y));
    var frame = 1.0;
    if (finish == 244u || finish == 246u) {
        frame -= (1.0 - smoothstep(0.012, 0.04 + border, abs(part.x - 0.5))) * 0.50;
    }
    let glass = glazing * frame * (1.0 - 0.0 * night);
    let seed_cell = cell + floor(anchor.xy * 1.7 + anchor.z * vec2<f32>(0.53, 1.07));
    let pane_seed = hash2(vec2<i32>(seed_cell));
    let inner = vec2<f32>(
        clamp((part.x - reveal) / max(0.05, 1.0 - 2.0 * reveal), 0.0, 1.0),
        clamp((part.y - sill) / max(0.05, head - sill), 0.0, 1.0));
    let tint = glass_look(glass_base * 1.5, inner, pane_seed, world, normal, px, select(0.0, 1.0, warm));
    let ledge = 1.0 - smoothstep(0.018, 0.077 + border * 0.3, min(part.y, 1.0 - part.y));
    let ribs = select(0.08, 0.20, finish == 244u || balcony);
    let rail = (1.0 - smoothstep(0.028, 0.078, abs(part.y - 0.22))) * select(0.0, 0.20, balcony);
    let fin = (1.0 - smoothstep(0.06, 0.16, jamb)) * select(0.0, 0.18, finish == 244u);
    let cladding = col * (0.94 + 0.09 * pane_seed + ledge * ribs * (1.0 - 0.6 * night) + rail + fin);
    var glow = 0.0;
    var roll = 0.0;
    if (!dark && g.tone.w > 0.0 && glass > 0.01) {
        let room_offset = tangent * ((cell.x + 0.5) * spacing);
        let room = anchor + vec3<f32>(room_offset, (cell.y + 0.5) * storey);
        glow = window_glow(room, finish == 246u, finish == 250u || finish == 251u || finish == 243u) * glass * detail;
        roll = room_roll(room);
        // blinds drawn down from the head of some lit windows, with slats, and a flickering
        // screen light in a few
        let blinds = step(0.62, fract(roll * 3.7 + 0.13));
        let drawn = 0.25 + 0.55 * fract(roll * 9.1);
        let covered = blinds * smoothstep(1.0 - drawn - 0.03, 1.0 - drawn + 0.03, inner.y);
        let slats = 0.70 + 0.30 * step(0.5, fract(inner.y * 9.0));
        glow = glow * mix(1.0, 0.30 * slats, covered);
    }
    // dark windows read as a pattern of black squares at night: unlit glass settles most of the
    // way to the wall colour so only the lit rooms stand out
    let unlit_tint = mix(tint, cladding * 0.92, 0.62 * night);
    return FacadeLook(mix(average, mix(cladding, unlit_tint, glass), detail), glass * detail, glow, roll);
}

fn previous_season(season: i32) -> i32 {
    switch (season) {
        case 0: { return 1; }
        case 1: { return 3; }
        case 2: { return 0; }
        default: { return 2; }
    }
}

// A stable landscape field staggers changes across neighboring plots without
// moving palette thresholds when the camera pans.
fn season_phase(world: vec3<f32>) -> f32 {
    let progress = g.shade.z;
    if (progress <= 0.0 || progress >= 1.0) {
        return progress;
    }
    let site = vnoise(world.xy * 0.010);
    let offset = (site - 0.5) * 2.2;
    return clamp(progress + offset * progress * (1.0 - progress), 0.0, 1.0);
}

fn field_palette(step: i32, season: i32) -> vec3<f32> {
    var colour = select(vec3<f32>(214.0, 178.0, 66.0), vec3<f32>(202.0, 164.0, 54.0), step == 1);
    switch (season) {
        case 0: { colour = vec3<f32>(150.0, 134.0, 100.0); }
        case 1: { colour = vec3<f32>(178.0, 148.0, 88.0); }
        case 2: { colour = vec3<f32>(130.0, 176.0, 84.0); }
        default: {}
    }
    return colour / 255.0;
}

fn groundcover_palette(step: i32, season: i32) -> vec3<f32> {
    let summer = array<vec3<f32>, 4>(
        vec3<f32>(92.0, 158.0, 62.0), vec3<f32>(106.0, 172.0, 72.0),
        vec3<f32>(80.0, 146.0, 58.0), vec3<f32>(120.0, 176.0, 76.0));
    let spring = array<vec3<f32>, 4>(
        vec3<f32>(118.0, 184.0, 84.0), vec3<f32>(132.0, 194.0, 96.0),
        vec3<f32>(104.0, 176.0, 76.0), vec3<f32>(146.0, 196.0, 100.0));
    let autumn = array<vec3<f32>, 4>(
        vec3<f32>(200.0, 172.0, 92.0), vec3<f32>(182.0, 146.0, 78.0),
        vec3<f32>(212.0, 188.0, 112.0), vec3<f32>(166.0, 140.0, 76.0));
    let winter = array<vec3<f32>, 4>(
        vec3<f32>(160.0, 146.0, 106.0), vec3<f32>(148.0, 134.0, 98.0),
        vec3<f32>(172.0, 158.0, 118.0), vec3<f32>(138.0, 128.0, 96.0));
    let i = step & 3;
    switch (season) {
        case 0: { return winter[i]; }
        case 1: { return autumn[i]; }
        case 2: { return spring[i]; }
        default: { return summer[i]; }
    }
}

fn leaf_palette(base: vec3<f32>, step: i32, dark: bool, season: i32) -> vec3<f32> {
    if (season == 1) { return autumn_leaf(step, dark); }
    if (season == 0) { return base; }
    return season_leaf(dark, season);
}


// ---- winter dressing ----

fn is_bark(c: vec3<f32>) -> bool {
    return near(c, 134.0, 114.0, 98.0);
}

// Bushes, hedges and yard shrubs: greens of their own, not the broadleaf colours, so they stay
// in leaf all winter under a heavy coat of snow.
fn is_shrub(c: vec3<f32>) -> bool {
    return near(c, 66.0, 122.0, 64.0) || near(c, 84.0, 140.0, 70.0)
        || leaf_step(c, 58.0, 116.0, 62.0) >= 0 || leaf_step(c, 48.0, 100.0, 56.0) >= 0;
}

// The sidewalk strip is drawn in the sidewalk colour with its blue running 181 to 191 across it
// (outer edge high), so winter can wear a footpath into it. Plain 186 is a sidewalk with no path.
fn is_sidewalk(c: vec3<f32>) -> bool {
    let d = c * 255.0;
    return abs(d.x - 198.0) < 0.6 && abs(d.y - 194.0) < 0.6 && d.z > 180.0 && d.z < 191.6;
}

// 0 not paving, 1 sidewalk, 2 plaza and forecourt paving, 3 kerb and barrier stone, 4 gravel shoulder.
fn paving_kind(c: vec3<f32>) -> i32 {
    if (is_sidewalk(c)) { return 1; }
    if (near(c, 206.0, 202.0, 194.0) || near(c, 194.0, 192.0, 202.0) || near(c, 208.0, 200.0, 198.0)
        // the darker squares of the downtown checker (0.93 of each paving colour) are paving too,
        // or they would take the snow differently and show a checkerboard under it
        || near(c, 194.0, 190.0, 182.0) || near(c, 191.0, 188.0, 180.0) || near(c, 180.0, 178.0, 188.0)
        || near(c, 193.0, 186.0, 184.0)
        // the town square: sand, light and dark flags and a pale edge
        || near(c, 216.0, 198.0, 162.0) || near(c, 204.0, 200.0, 192.0) || near(c, 188.0, 184.0, 178.0)
        || near(c, 226.0, 222.0, 214.0)) { return 2; }
    if (near(c, 166.0, 162.0, 158.0) || near(c, 170.0, 168.0, 164.0)) { return 3; }
    if (near(c, 150.0, 141.0, 118.0)) { return 4; }
    return 0;
}

// Snow on paving: sidewalks lie under snow with a trodden footpath worn along them, plazas keep
// winding desire lines through the snow, kerb stone and shoulders are mostly buried. Cleared and
// trodden snow shows wet stone, never grass.
fn paving_snow(col: vec3<f32>, kind: i32, base: vec3<f32>, world: vec3<f32>, px: f32) -> vec3<f32> {
    let cover = smoothstep(0.06, 0.7, g.wx.x);
    if (cover <= 0.0 || kind == 0) { return col; }
    let w = world.xy;
    let lumps = vnoise(w / 2.4 + vec2<f32>(5.0, 1.0)) * 0.6 + vnoise(w / 0.8) * 0.4;
    var amount = 0.0;
    var trodden = 0.0;
    if (kind == 1) {
        amount = 0.86;
        // the footpath: a band along the strip, with gaps where it is drifted over
        let u = clamp((base.b * 255.0 - 181.0) / 10.0, 0.0, 1.0);
        let off = abs(base.b * 255.0 - 186.0) < 0.5;
        let band = 1.0 - smoothstep(0.10, 0.19, abs(u - 0.70));
        trodden = select(band, 0.0, off) * smoothstep(0.18, 0.40, lumps + 0.35);
        amount = amount * (0.88 + 0.12 * lumps);
    } else if (kind == 2) {
        // an even blanket with a little texture, so no tile reads as bare while its neighbour is white
        amount = 0.90 * (0.92 + 0.08 * lumps);
        // wide cleared paths across the open paving, and two wheel tracks along the lot
        let line = abs(vnoise(w / 17.0 + vec2<f32>(3.0, 8.0)) - 0.5);
        let line2 = abs(vnoise(w / 23.0 + vec2<f32>(9.0, 2.0)) - 0.5);
        let paths = max(1.0 - smoothstep(0.008, 0.024, line), 1.0 - smoothstep(0.007, 0.02, line2));
        let lane = fract(w.y / 11.0 + 0.3 * vnoise(vec2<f32>(w.x / 30.0, 1.0)));
        let wheels = max(1.0 - smoothstep(0.02, 0.05, abs(lane - 0.40)), 1.0 - smoothstep(0.02, 0.05, abs(lane - 0.56)))
            * smoothstep(0.35, 0.6, vnoise(vec2<f32>(w.x / 14.0, w.y / 40.0) + vec2<f32>(2.0, 5.0)));
        trodden = max(paths * 0.85, wheels * 0.6);
    } else if (kind == 3) {
        amount = 0.62 * smoothstep(0.1, 0.5, lumps);
    } else {
        amount = 0.80 * smoothstep(0.05, 0.4, lumps + 0.25);
    }
    let wet = col * vec3<f32>(0.80, 0.82, 0.86);
    var c = mix(col, vec3<f32>(0.945, 0.962, 0.984), amount * cover * (1.0 - trodden));
    c = mix(c, wet, trodden * cover * 0.8);
    // the packed edge of a footpath: a slightly bluer rim of heaped snow
    return c;
}

// Snow on any surface that faces up, by the world-up direction of the face rather than by asset:
// roofs, ledges, tower tops, setbacks, lawns, car roofs and the top of every branch. Paving is
// only dusted and pines keep their dark green underneath a white cap.
fn snow_on_surface(col: vec3<f32>, base: vec3<f32>, world: vec3<f32>, n: vec3<f32>, exempt: bool) -> vec3<f32> {
    if (crown_colour(base)) {
        return col;
    }
    let reach = g.wx.x * 1.3 - 0.15;
    let pine = near(base, 46.0, 104.0, 72.0);
    let bark = is_bark(base);
    let shrub = is_shrub(base);
    // neighbourhoods fill at slightly different depths
    let h = vnoise(world.xy / 21.0) * 0.5 + 0.12;
    let cover = smoothstep(h - 0.12, h + 0.12, reach);
    var up = smoothstep(0.30, 0.75, n.z);
    if (pine) {
        // heavy snow on the upper part of each tier (the normal swings up towards the tip of a
        // smooth cone), and a patchy dusting on the flat faces of the street pines
        let patchy = 0.55 * smoothstep(0.3, 0.5, n.z)
            * smoothstep(0.30, 0.55, vnoise(world.xy * 1.4 + vec2<f32>(world.z * 1.1, 2.0)));
        up = max(smoothstep(0.64, 0.84, n.z), patchy);
    }
    if (bark) {
        // snow rides the top of a branch, and a thin line of it on the upper flank
        up = smoothstep(-0.15, 0.40, n.z);
    }
    if (shrub) {
        // a bush under snow: the top is white and the sides are plastered in clumps, with a
        // little dark green showing through
        let clumps = smoothstep(0.25, 0.55, vnoise(world.xy * 2.1 + vec2<f32>(world.z * 3.0, 1.0)));
        up = max(smoothstep(0.35, 0.8, n.z), 0.80 * clumps);
    }
    var amount = up * cover;
    if (bark) {
        amount = amount * (0.72 + 0.28 * vnoise(world.xy * 1.7 + vec2<f32>(world.z * 2.0, 0.0)));
    }
    let sat = max(base.r, max(base.g, base.b)) - min(base.r, min(base.g, base.b));
    let pk = paving_kind(base);
    if (pk != 0 && n.z > 0.8) {
        return paving_snow(col, pk, base, world, 0.1);
    }
    if (exempt && n.z > 0.9 && sat < 0.12 && !is_green(base) && !bark) {
        // paving: a dusting with cleared patches, not a blanket
        amount = amount * 0.7 * smoothstep(0.28, 0.58, vnoise(world.xy / 2.3 + vec2<f32>(4.0, 9.0)));
    }
    return mix(col, vec3<f32>(0.945, 0.962, 0.984), amount);
}

// Surface of open snow: long soft drifts laid by the wind, lighter on their crests and a little
// cooler in the hollows, fading out as a pixel covers more ground.
fn snow_relief(col: vec3<f32>, w: vec2<f32>, amount: f32) -> vec3<f32> {
    let wind = g.wx.zw;
    let wl = length(wind);
    let dir = select(vec2<f32>(0.8, 0.6), wind / max(wl, 0.01), wl > 0.5);
    let along = dot(w, dir);
    let across = dot(w, vec2<f32>(-dir.y, dir.x));
    let ridge = vnoise(vec2<f32>(along / 13.0, across / 3.4)) * 0.55
        + vnoise(vec2<f32>(along / 4.6, across / 1.25)) * 0.30
        + vnoise(w / 0.7) * 0.15;
    let hollow = 1.0 - smoothstep(0.32, 0.55, ridge);
    let broad = vnoise(w / 46.0 + vec2<f32>(11.0, 4.0)) * 0.65 + vnoise(w / 19.0 + vec2<f32>(2.0, 7.0)) * 0.35;
    var c = col * (0.93 + 0.14 * ridge) * (0.90 + 0.16 * broad);
    c = mix(c, c * vec3<f32>(0.88, 0.93, 1.04), hollow * 0.75);
    c = mix(c, c * vec3<f32>(0.96, 0.97, 0.94), smoothstep(0.62, 0.8, broad) * 0.5);
    return mix(col, c, amount);
}

// Farmland and woodlots past the edge of the playable map, so a green countryside runs
// on instead of stopping at a square. Fields share the in-map palette, carry hedgerows
// only while they are resolvable, and fade into plain land with distance from the edge.
fn exterior_country(col: vec3<f32>, w: vec2<f32>, px: f32) -> vec3<f32> {
    let size = 1.0 / g.terrain.z;
    let outside = length(max(max(-w, w - vec2<f32>(size)), vec2<f32>(0.0)));
    let reach = smoothstep(0.0, 160.0, outside) * (1.0 - smoothstep(2400.0, 5600.0, outside));
    if (reach <= 0.0) {
        return col;
    }
    // each district of farms is laid out on its own slightly turned grid
    let district = vec2<i32>(floor(w / 2600.0));
    let turn = (hash2(district) - 0.5) * 0.7;
    let cs = cos(turn);
    let sn = sin(turn);
    let r = vec2<f32>(cs * w.x - sn * w.y, sn * w.x + cs * w.y);
    let span = vec2<f32>(560.0 + 260.0 * hash2(district + vec2<i32>(3, 9)), 430.0);
    let cell = vec2<i32>(floor(r / span));
    let f = fract(r / span);
    let pick = i32(hash2(cell + vec2<i32>(17, 3)) * 13.0);
    let tone = 0.95 + 0.10 * hash2(cell + vec2<i32>(5, 41));
    // the in-map field palette, with pasture (the plain land) as the commonest use
    var crop = col;
    switch (pick) {
        case 0: { crop = vec3<f32>(176.0, 198.0, 106.0) / 255.0; }
        case 1: { crop = vec3<f32>(198.0, 186.0, 124.0) / 255.0; }
        case 2: { crop = vec3<f32>(140.0, 172.0, 96.0) / 255.0; }
        case 3: { crop = vec3<f32>(206.0, 194.0, 140.0) / 255.0; }
        case 4: { crop = vec3<f32>(222.0, 194.0, 100.0) / 255.0; }
        case 5: { crop = vec3<f32>(170.0, 134.0, 94.0) / 255.0; }
        case 6: { crop = vec3<f32>(168.0, 190.0, 110.0) / 255.0; }
        default: {}
    }
    var c = mix(col, crop * tone, 0.85);
    let edge = min(min(f.x, 1.0 - f.x) * span.x, min(f.y, 1.0 - f.y) * span.y);
    let hedge = (1.0 - smoothstep(1.5, 4.0 + px, edge)) * (1.0 - smoothstep(5.0, 30.0, px));
    c = mix(c, col * vec3<f32>(0.55, 0.70, 0.50), hedge * 0.75);
    // woodlots on the poorer ground between the farms, with ragged soft edges
    let lot = vnoise(w / 640.0) * 0.55 + vnoise(w / 230.0 + vec2<f32>(11.0, 4.0)) * 0.3
        + vnoise(w / 70.0 + vec2<f32>(3.0, 8.0)) * 0.15;
    let wood = smoothstep(0.60, 0.68, lot);
    let canopy = vec3<f32>(0.26, 0.42, 0.20) * (0.86 + 0.28 * vnoise(w / 9.0));
    c = mix(c, canopy, wood);
    return mix(col, c, reach);
}

// The ploughed banks along a kerb (kind 1) and the worn lanes of a cleared road (kind 2). The
// geometry carries a position across the strip in its blue channel.
fn road_dress(kind: i32, kb: vec3<f32>, world: vec3<f32>, n: vec3<f32>, px: f32, gradb: vec2<f32>) -> vec3<f32> {
    let w = world.xy;
    let cover = smoothstep(0.06, 0.7, g.wx.x) * select(0.0, 1.0, g.look.y > 0.5);
    if (kind == 3) {
        // Traffic crossing a junction churns its slush into broken patches instead
        // of the parallel wheel paths of a lane. Match the lanes' average cover and
        // contrast so the paving does not read as a separate dark polygon.
        let asphalt = vec3<f32>(108.0, 108.0, 120.0) / 255.0;
        let paved = textured_surface(asphalt, asphalt, world, n, px, true, false);
        let detail = 1.0 - smoothstep(0.10, 0.45, px);
        let churn = vnoise(w / 0.85) * 0.55 + vnoise(w / 0.32 + vec2<f32>(5.0, 2.0)) * 0.45;
        let patches = mix(0.28, 0.12 + 0.4 * smoothstep(0.3, 0.8, churn), detail);
        let wet = mix(paved, paved * 0.80, cover * (1.0 - patches) * 0.7 * detail);
        let salt = cover * (0.04 + 0.08 * smoothstep(0.31, 0.75, vnoise(w / 4.0)));
        let salted = mix(wet, vec3<f32>(0.66, 0.67, 0.69), salt);
        let slush = cover * clamp(0.06 + 0.5 * patches, 0.0, 0.8);
        return mix(salted, vec3<f32>(0.70, 0.71, 0.73), slush);
    }
    if (kind == 1) {
        let t = clamp((kb.b - 140.0) / 113.0, 0.0, 1.0);
        let wob = vnoise(w / 3.3) * 0.6 + vnoise(w / 1.1) * 0.4;
        // the outer edge of the bank wanders, and the bank grows with the cover
        let width = (0.55 + 0.45 * wob) * smoothstep(0.02, 0.45, cover);
        if (t > width + 0.03 || cover < 0.03) {
            discard;
        }
        // a heaped ridge: it rises from the road side, crests, and slopes off to the outer side.
        // The fake slope is lit by the sun so the bank reads as relief, not a flat band.
        let tt = t / max(width, 0.1);
        let slope = select(-1.0, 1.0, tt < 0.42) * (1.0 - smoothstep(0.0, 0.5, abs(tt - 0.42)));
        let dir = normalize(gradb + vec2<f32>(0.0001, 0.0));
        let nn = normalize(vec3<f32>(-dir * slope * 1.3, 1.0));
        let relief = clamp(dot(nn, g.sun.xyz) - g.sun.z, -0.5, 0.5);
        // dirty grey at the road side, clean white on the crest
        var c = mix(vec3<f32>(0.58, 0.57, 0.58), vec3<f32>(0.82, 0.86, 0.93), smoothstep(0.02, 0.18, tt));
        c = mix(c, vec3<f32>(0.955, 0.968, 0.99), smoothstep(0.16, 0.40, tt));
        c *= 1.0 + relief * 0.8 - 0.14 * (1.0 - smoothstep(0.06, 0.5, tt)) * vnoise(w * 2.6);
        return c;
    }
    let hw = (kb.r - 200.0) / 4.0;
    let u = clamp((kb.b - 20.0) / 230.0, 0.0, 1.0);
    let asphalt = vec3<f32>(108.0, 108.0, 120.0) / 255.0;
    let paved = textured_surface(asphalt, asphalt, world, n, px, true, false);
    let x = abs(u * 2.0 - 1.0) * hw;
    let lanes = max(1.0, round(hw / 3.6));
    let lw = hw / lanes;
    let c = x - (floor(x / lw) + 0.5) * lw;
    let detail = 1.0 - smoothstep(0.10, 0.45, px);
    // two wheel paths in every lane, bare and wet, with snow left between them and at the kerb
    let track = (1.0 - smoothstep(0.10, 0.36, abs(abs(c) - 0.88))) * detail;
    let kerb = smoothstep(hw - 1.6, hw - 0.5, x);
    let crown = mix(0.45, 1.0 - smoothstep(0.3, 0.9, abs(c)), detail);
    let broken = 0.85 + 0.3 * vnoise(w / 2.6 + vec2<f32>(3.0, 1.0));
    let slush = cover * clamp((0.07 + 0.24 * crown + 0.72 * kerb) * (1.0 - 0.8 * track) * broken, 0.0, 0.9);
    let wet = mix(paved, paved * 0.80, track * cover);
    // a pale salt haze dries out along the edges in broken streaks
    let edge_band = smoothstep(hw - 4.2, hw - 1.4, x) * (1.0 - smoothstep(hw - 1.0, hw - 0.3, x));
    let streak = smoothstep(0.35, 0.70, vnoise(vec2<f32>(w.x / 2.4, w.y / 2.4) + vec2<f32>(4.0, 9.0)));
    let haze = cover * edge_band * (0.20 + 0.20 * streak);
    let salted = mix(wet, vec3<f32>(0.66, 0.67, 0.69), haze);
    // grey slush where the road meets the bank
    let gutter = cover * smoothstep(hw - 0.9, hw - 0.1, x);
    let dirty = mix(salted, vec3<f32>(0.50, 0.50, 0.52), gutter * 0.55);
    return mix(dirty, vec3<f32>(0.70, 0.71, 0.73), slush * (1.0 - gutter * 0.5));
}

// Matches the terrain material tag set by the heightfield mesh builder.
const TERRAIN_SURFACE: u32 = 253u;

@fragment
fn fs_main(v: VOut) -> FOut {
    var n = normalize(v.normal);
    if (g.look.z > 0.5) {
        // Analysis views use their own flat, stable lighting and skip surface textures.
        var col = v.color.rgb;
        let code = u32(round(v.color.a * 255.0));
        if (v.id == 0u && code == 255u
            && near(col, 247.0, 248.0, col.b * 255.0) && col.b * 255.0 > 135.0) {
            discard; // snow-only pavement
        }
        if (code != 1u && code != 254u) {
            let lum = dot(col, vec3<f32>(0.3, 0.59, 0.11));
            col = mix(vec3<f32>(lum), col, 0.12);
        }
        let light = dot(n, vec3<f32>(0.36, -0.48, 0.80));
        col *= mix(0.74, 1.0, smoothstep(-0.22, 0.76, light));
        var map: FOut;
        map.colour = vec4<f32>(col, 1.0);
        map.aux = vec4<u32>(bitcast<u32>(v.dist), (v.id & 0x00ffffffu) | packed_surface(n, 0u), 0u, 1u);
        return map;
    }
    var l = dot(n, g.sun.xyz);
    // the true normal of the triangle: steep rock is shaded in flat facets, not in the smooth
    // gradients that interpolated vertex normals give on a coarse grid
    let world_dx = dpdx(v.world);
    let world_dy = dpdy(v.world);
    var gradb = vec2<f32>(1.0, 0.0);
    {
        // how the blue channel (a marker for the position across a strip) grows over the ground
        let db = vec2<f32>(dpdx(v.color.b), dpdy(v.color.b)) * 255.0;
        let det = world_dx.x * world_dy.y - world_dx.y * world_dy.x;
        if (abs(det) > 1e-9) {
            gradb = vec2<f32>(db.x * world_dy.y - db.y * world_dx.y,
                -db.x * world_dy.x + db.y * world_dx.x) / det;
        }
    }
    var facet = normalize(cross(world_dx, world_dy));
    if (dot(facet, n) < 0.0) {
        facet = -facet;
    }
    let a = v.color.a;
    let code = u32(round(a * 255.0));
    let ground = v.id == 0u;
    let base_terrain = ground && code == TERRAIN_SURFACE;
    var rc = v.color.rgb;
    if (ground && !base_terrain && code == 255u && near(rc, 196.0, 126.0, 78.0)) {
        // The muted roadworks cones use a fixed marker. Sandstone can be the
        // same colour, so the base terrain is excluded before interpreting it.
        let stripe = step(0.5, fract((v.world.x + v.world.y) / 1.4));
        rc = mix(vec3<f32>(0.30, 0.28, 0.27), vec3<f32>(0.55, 0.41, 0.31), stripe);
    }
    var haze = false;
    let hz = max(haze_step(rc, 88.0, 150.0, 76.0), haze_step(rc, 70.0, 128.0, 66.0));
    if (hz >= 0) {
        // a far crown: the same colour as the near one, eight steps up in blue
        haze = true;
        rc.b = rc.b - 8.0 / 255.0;
    }
    var col = rc;
    if (is_bark(rc)) {
        // bark runs from warm brown to silver grey from tree to tree, and a little in lightness
        let cell = vec2<i32>(floor(v.world.xy / 4.5));
        col = mix(vec3<f32>(0.55, 0.45, 0.36), vec3<f32>(0.52, 0.50, 0.48), hash2(cell))
            * (0.88 + 0.22 * hash2(cell + vec2<i32>(7, 3)));
    }
    let finish = select(0u, code, code >= 240u && code <= 251u);
    let cel = a > 0.5;
    let keep = finish == 0u && a > 0.001 && a < 0.999;
    let exempt = v.id == 16777215u;
    var dress = 0;
    if (ground && cel) {
        let kb = rc * 255.0;
        if (abs(kb.r - 247.0) < 0.6 && abs(kb.g - 248.0) < 0.6 && kb.b > 135.0) {
            dress = 1;
        } else if (abs(kb.g - 246.0) < 0.6 && kb.r > 199.0 && kb.r < 253.0 && kb.b > 12.0) {
            dress = 2;
        } else if (abs(kb.r - 108.0) < 0.3 && abs(kb.g - 108.0) < 0.3 && abs(kb.b - 121.0) < 0.3) {
            // junction paving: asphalt with a blue of 121, told apart only for winter
            dress = 3;
        }
    }
    let snowy_view = g.look.y > 0.5 && g.look.z < 0.5;
    if (dress == 1 && !snowy_view) {
        discard;
    }
    if (dress == 3 && !snowy_view) {
        dress = 0;
    }
    let coastal_rock = !ground && near(col, 143.0, 138.0, 129.0);
    if (v.tint != 0u) {
        if (near(col, 255.0, 0.0, 255.0)) {
            col = vec3<f32>(f32((v.tint >> 16u) & 255u), f32((v.tint >> 8u) & 255u), f32(v.tint & 255u)) / 255.0;
        }
    }
    let rock_terrain = base_terrain && g.rock[5].w > 0.5 && water_kind(col) == 0;
    if (rock_terrain || coastal_rock) {
        // Use the heightfield's continuous normal for the material and lighting.
        // Blend in the real face only where coarse geometry undersells a steep
        // slope, without flipping whole triangles from one material to another.
        let slope = (1.0 - smoothstep(0.62, 0.94, facet.z)) * 0.32;
        if (coastal_rock) {
            n = normalize(vec3<f32>(n.xy, 0.28));
        } else {
            n = normalize(mix(n, facet, slope));
        }
        l = dot(n, g.sun.xyz);
        let base = select(vec3<f32>(116.0, 172.0, 92.0) / 255.0, col, g.rock[7].z > 0.5);
        col = terrain_look(v.world, n, world_dx, world_dy, base);
    }
    if (base_terrain && g.look.z < 0.5 && is_green(col) && min(col.r, min(col.g, col.b)) < 0.8) {
        col = exterior_country(col, v.world.xy, g.screen.z * v.dist);
    }
    var emissive = false;
    var haze_twigs = false;
    let season = i32(g.look.x + 0.5);
    let previous = previous_season(season);
    var gkind = 0;
    var wkind = 0;
    if (ground && cel && g.look.z < 0.5) {
        wkind = water_kind(col);
        if (wkind == 0) {
            gkind = ground_kind(col);
        }
    }
    var dressed = false;
    if (dress != 0) {
        gkind = 0;
        dressed = true;
        col = road_dress(dress, rc * 255.0, v.world, n, g.screen.z * v.dist, gradb);
        if (g.look.z > 0.5 && dress >= 2) {
            // map views take the plain road colour
            col = vec3<f32>(108.0, 108.0, 120.0) / 255.0;
        }
    }
    let pstep = patch_step(col);
    if (pstep >= 0) {
        let phase = season_phase(v.world);
        let litter = select(select(0.0, 1.0 - phase, season == 0), phase, season == 1);
        let tile = v.world.xy / 0.22;
        let cell = vec2<i32>(floor(tile));
        let chance = hash2(cell);
        let tilt = hash2(cell + vec2<i32>(17, -3)) - 0.5;
        let d = fract(tile) - vec2<f32>(0.5);
        let leaf = vec2<f32>(d.x + tilt * d.y, d.y - tilt * d.x);
        if (g.look.z > 0.5 || g.look.y > 0.5 || v.dist * g.screen.z > 0.45
            || chance > 0.70 * litter || abs(leaf.x) * 1.3 + abs(leaf.y) > 0.45) {
            discard;
        }
        col = autumn_leaf(pstep, pstep >= 2) * (0.70 + 0.21 * chance);
    }
    var is_cover = false;
    if (cel && !ground) {
        let gs = leaf_step(col, 100.0, 168.0, 58.0);
        let fs = leaf_step(col, 246.0, 206.0, 30.0);
        let ws = leaf_step(col, 212.0, 176.0, 60.0);
        let bs = leaf_step(col, 232.0, 188.0, 70.0);
        if (gs >= 0) {
            is_cover = true;
            col = mix(groundcover_palette(gs, previous), groundcover_palette(gs, season),
                season_phase(v.world)) / 255.0;
        }
        if (ws >= 0) {
            is_cover = true;
            col = mix(field_palette(ws, previous), field_palette(ws, season), season_phase(v.world));
        }
        if (fs >= 0) {
            var fc = vec3<f32>(250.0, 214.0, 70.0);
            if (fs == 1) { fc = vec3<f32>(250.0, 248.0, 238.0); }
            if (fs == 2) { fc = vec3<f32>(240.0, 128.0, 166.0); }
            if (fs == 3) { fc = vec3<f32>(156.0, 116.0, 208.0); }
            let dormant = vec3<f32>(153.0, 132.0, 84.0);
            let winter = mix(f32(previous == 0), f32(season == 0), season_phase(v.world));
            let autumn = mix(f32(previous == 1), f32(season == 1), season_phase(v.world));
            col = mix(fc, dormant, max(winter, autumn * 0.86)) / 255.0;
        }
        if (bs >= 0) {
            let dormant = mix(f32(previous == 2 || previous == 0),
                f32(season == 2 || season == 0), season_phase(v.world));
            col = mix(vec3<f32>(226.0, 192.0, 92.0), vec3<f32>(139.0, 135.0, 88.0), dormant) / 255.0;
        }
    }
    if (ground && near(col, 247.0, 248.0, 253.0) && (g.look.y < 0.5 || g.look.z > 0.5)) {
        discard;
    }
    var glow = vec3<f32>(0.0);
    var glow_amount = 0.0;
    if (g.look.z < 0.5) {
        // Seasonal palettes ease from the previous season.
        if (ground && is_green(col)) {
            col = mix(season_ground(col, previous), season_ground(col, season), season_phase(v.world));
        }
        if (cel) {
            let s1 = leaf_step(col, 88.0, 150.0, 76.0);
            let s2 = leaf_step(col, 70.0, 128.0, 66.0);
            if (s1 >= 0 || s2 >= 0) {
                let presence = leaf_presence(v.world);
                if (presence < 0.999) {
                    // leaves go in clumps: the crown thins into holes, then nothing
                    let clump = hash2(vec2<i32>(floor(v.world.xy * 1.7 + v.world.z * vec2<f32>(0.9, 1.3))));
                    if (clump >= presence) {
                        if (!haze) {
                            discard;
                        }
                        // far away the bare crown is a soft haze of twigs: a sparse, steady
                        // screen door of grey brown, not single pixel lines
                        let door = hash2(vec2<i32>(floor(v.clip.xy * 0.5)));
                        if (door > 0.44 * (1.0 - presence)) {
                            discard;
                        }
                        haze_twigs = true;
                    }
                }
                let step = max(s1, s2);
                let dark = s2 >= 0;
                col = mix(leaf_palette(col, step, dark, previous), leaf_palette(col, step, dark, season), season_phase(v.world));
                if (step == 3) {
                    let spring = mix(f32(previous == 2), f32(season == 2), season_phase(v.world));
                    let blossom = smoothstep(0.69, 0.82, vnoise(v.room_anchor.xy * 0.083));
                    col = mix(col, vec3<f32>(0.79, 0.62, 0.66), spring * blossom * 0.76);
                }
                let foliage = vnoise(v.world.xy * 0.95 + v.world.z * 0.63);
                let grove = vnoise(v.world.xy * 0.045 + vec2<f32>(3.7, 9.1));
                let crown_lift = 0.90 + 0.20 * smoothstep(0.20, 0.85, n.z);
                let tint_shift = mix(vec3<f32>(0.92, 1.04, 0.93), vec3<f32>(1.07, 1.01, 0.89), grove);
                col = col * (0.84 + foliage * 0.30) * crown_lift * tint_shift;
                if (haze_twigs) {
                    col = vec3<f32>(0.50, 0.44, 0.40) * (0.88 + 0.24 * foliage);
                }
            }
        }
        // Buildings brighten in neighborhoods, followed by continuously lit
        // lamps and vehicles. A window or paired set of lights never samples an outline id.
        if (!cel && g.tone.w > 0.0 && (near(col, 98.0, 156.0, 204.0) || near(col, 64.0, 88.0, 118.0))) {
            glow = window_colour(room_roll(v.room_anchor));
            glow_amount = window_glow(v.room_anchor, near(col, 64.0, 88.0, 118.0), false);
        }
        if (!cel && near(col, 255.0, 236.0, 150.0)) {
            glow = vec3<f32>(1.0, 0.95, 0.76);
            glow_amount = g.look.w;
        }
        if (!cel && near(col, 222.0, 36.0, 44.0)) {
            glow = vec3<f32>(1.0, 0.18, 0.15);
            glow_amount = g.look.w;
        }
        // snow
        if (g.look.y > 0.5) {
            // patches go white as the cover deepens; full cover is the plain winter look
            let reach = g.wx.x * 1.3 - 0.15;
            if (ground) {
                if (col.g > col.b + 0.08 && col.g > col.r - 0.06) {
                    // drifts with rounded edges that join up as the cover deepens
                    let h = vnoise(v.world.xy / 16.0) * 0.7 + vnoise(v.world.xy / 5.0) * 0.3;
                    // planted medians and lot edges are covered first, not last
                    let whiteness = smoothstep(h - 0.11, h + 0.11, reach + 0.3);
                    col = mix(col, vec3<f32>(236.0, 241.0, 247.0) / 255.0, whiteness);
                }
            } else if (is_cover) {
                let h = vnoise(v.world.xy / 16.0) * 0.7 + vnoise(v.world.xy / 5.0) * 0.3;
                col = mix(col, vec3<f32>(228.0, 235.0, 244.0) / 255.0, smoothstep(h - 0.11, h + 0.11, reach));
            }
        }
        // rain: wet roads and ground are darker and a little bluer, wet roofs slightly so
        if (g.wx.y > 0.01 && v.tint == 0u) {
            let wet = g.wx.y;
            let is_white = col.r > 0.88 && col.g > 0.88;
            if (!cel && !is_white) {
                col = col * vec3<f32>(1.0 - 0.28 * wet, 1.0 - 0.25 * wet, 1.0 - 0.15 * wet);
            } else if (cel && n.z > 0.35 && !is_white) {
                col = col * (1.0 - 0.1 * wet);
            }
        }
    } else if (!keep) {
        let lum = dot(col, vec3<f32>(0.3, 0.59, 0.11));
        col = mix(vec3<f32>(lum), col, 0.12);
    }
    if (wkind > 0) {
        // At a grazing angle a pixel can span much more water than the
        // camera-relative footprint suggests. Filter both wave scales accordingly.
        let water_px = max(length(world_dx.xy), length(world_dy.xy));
        n = wave_normal(v.world.xy, water_px, wkind == 2);
        col = water_colour(wkind, v.world, water_px, n);
    } else if (gkind > 0) {
        let snowy = min(col.r, min(col.g, col.b)) > 0.88;
        let pixel = sqrt(max(dot(world_dx.xy, world_dx.xy), dot(world_dy.xy, world_dy.xy)));
        let slope = select(0.0, length(n.xy) / max(n.z, 0.05), base_terrain);
        col = ground_detail(col, rc, gkind, v.world.xy, v.dist, pixel, slope, snowy);
        if (snowy) {
            col = snow_relief(col, v.world.xy, 1.0 - 0.8 * smoothstep(0.8, 3.0, g.screen.z * v.dist));
        }
        if ((gkind == 1 || gkind == 4) && !snowy) {
            col = grass_soil(col, v.world, n, g.screen.z * v.dist);
        }
    }
    var facade_glass = 0.0;
    let window_pane = !cel && !ground && v.tint == 0u
        && (near(rc, 98.0, 156.0, 204.0) || near(rc, 64.0, 88.0, 118.0));
    if (window_pane && g.look.z < 0.5 && abs(n.z) < 0.5) {
        // a window drawn as its own face: its first corner is the anchor, so the pane's own
        // width and height are not known; a typical window is assumed
        let along = dot(v.world.xy - v.room_anchor.xy, vec2<f32>(-n.y, n.x));
        let pane = vec2<f32>(fract(abs(along) / 1.4), clamp(abs(v.world.z - v.room_anchor.z) / 1.5, 0.0, 1.0));
        let seed = hash2(vec2<i32>(floor(v.room_anchor.xy * 3.1 + v.room_anchor.z * 1.7)));
        let footprint = sqrt(max(dot(world_dx, world_dx), dot(world_dy, world_dy)));
        col = glass_look(col, pane, seed, v.world, n, footprint, 0.0);
        // glass in sun is shaded with everything else below; glass turned away is dimmer
        if (l <= 0.02) {
            col *= 0.80;
        }
    }
    if (!emissive && g.look.z < 0.5 && v.tint == 0u && wkind == 0 && !dressed) {
        if (finish == 0u) {
            let plain = col;
            col = textured_surface(col, rc, v.world, n, g.screen.z * v.dist, cel, !ground && !exempt);
            if (cel && !ground) {
                // brick courses, tile seams and streaks are noise up close on a lit face and
                // shimmer far away: less contrast in the sun, none at a distance
                let calm = (1.0 - smoothstep(0.18, 0.56, g.screen.z * v.dist))
                    * (1.0 - 0.24 * smoothstep(0.3, 0.85, l));
                col = mix(plain, col, calm);
            }
        } else {
            let footprint = sqrt(max(dot(world_dx, world_dx), dot(world_dy, world_dy)));
            if ((finish >= 243u && finish <= 246u) || finish >= 250u) {
                let facade = facing_facade(col, finish, v.world, v.room_anchor, n, footprint);
                col = facade.colour;
                facade_glass = facade.glass;
                glow = window_colour(facade.roll);
                glow_amount = facade.glow;
            } else {
                col = dressed_surface(col, finish, v.world, v.room_anchor, n, footprint);
            }
        }
    }
    if (g.look.y > 0.5 && g.look.z < 0.5 && (cel || is_green(rc)) && !ground && !emissive
        && v.tint == 0u && wkind == 0 && !is_cover) {
        col = snow_on_surface(col, rc, v.world, n, exempt);
    }
    if (g.look.y > 0.5 && g.look.z < 0.5 && ground && cel && wkind == 0 && !dressed) {
        let pk = paving_kind(rc);
        if (pk != 0) {
            col = paving_snow(col, pk, rc, v.world, g.screen.z * v.dist);
        }
    }
    var k = 1.0;
    if (cel && (ground || coastal_rock) && wkind == 0) {
        // hillshade: stepped tones by how the slope faces the sun compared with level ground
        var d = l - g.sun.z;
        if (g.rock[7].z > 0.5) {
            // flat desert and sea flats must read flat: a faint swell of the land is not shaded
            d = d * (1.0 - 0.86 * smoothstep(0.90, 0.985, n.z));
        }
        let rock_grade = smoothstep(0.68, 0.95, n.z);
        k = clamp(1.0 + d * mix(0.42, 1.25, rock_grade), 0.71, 1.12);
    } else if (cel && wkind == 0) {
        if (g.look.z > 0.5) {
            // map views keep the three flat steps
            if (n.z > 0.9) {
                k = 1.0;
            } else if (l > 0.45) {
                k = 0.93;
            } else if (l > 0.1) {
                k = 0.8;
            } else {
                k = 0.66;
            }
        } else {
            // a continuous tone by how the face meets the sun: roofs and sunlit walls bright,
            // walls turned away settle into a deep shade that the sky fill then colours
            let facing = smoothstep(-0.18, 0.68, l);
            let up = smoothstep(0.55, 0.95, n.z);
            k = mix(0.54, 1.00, facing) + 0.06 * up;
        }
    }
    if (cel && wkind == 0 && g.look.z < 0.5) {
        // moon and sky fill: faces turned from the moon keep their shape instead of going black
        let moon_fill = clamp(g.look.w * 1.25, 0.0, 1.0);
        k = mix(k, max(k, 0.90), moon_fill);
    }
    var sunlit = 1.0;
    if (l > 0.02 && k > g.shade.x && wkind == 0) {
        sunlit = lit(v.world, n);
        k = mix(g.shade.x, k, sunlit);
    }
    if (g.resolve.w > 0.5 && g.look.z < 0.5 && v.dist * g.screen.z < 0.23) {
        let footprint = v.dist * g.screen.z;
        let grain = vnoise(v.world.xy * 6.4 + v.world.z * vec2<f32>(4.9, 8.1));
        let detail = 1.0 - smoothstep(0.06, 0.23, footprint);
        col *= 1.0 + (grain - 0.5) * 0.22 * detail;
    }
    let material_colour_srgb = col;
    let material_lin = srgb_to_linear(material_colour_srgb);
    var col_lin = srgb_to_linear(material_colour_srgb * k);
    let view_dir = normalize(g.eye.xyz - v.world);
    if (!emissive && g.look.z < 0.5 && wkind == 0) {
        // Warm sun against cool sky: lit faces lean golden (stronger at sunset/sunrise),
        // shade is filled by cool Rayleigh sky hemisphere light instead of flat darkening.
        let sh = clamp((0.97 - k) * 2.6, 0.0, 1.0);
        let low_sun = 1.0 - smoothstep(0.10, 0.60, g.sun.z);
        let warm = mix(vec3<f32>(1.10, 1.01, 0.89), vec3<f32>(1.32, 0.93, 0.58), low_sun);
        let cool = mix(vec3<f32>(0.72, 0.89, 1.28), vec3<f32>(0.64, 0.80, 1.36), low_sun);
        let clear = 1.0 - g.shade.w;
        let dusk = clamp(g.look.w * 1.25, 0.0, 1.0);
        let cool_night = mix(cool, vec3<f32>(0.90, 0.98, 1.12), 0.72 * dusk);
        col_lin = col_lin * mix(vec3<f32>(1.0), mix(warm, cool_night, sh), clear);
        let rim = pow(1.0 - max(0.0, dot(view_dir, n)), 3.0) * smoothstep(0.15, 0.90, n.z + 0.35);
        col_lin += vec3<f32>(0.10, 0.14, 0.22) * rim * 0.22 * clear * (1.0 - dusk) * (0.4 + 0.6 * sunlit);
    }
    if (!emissive) {
        let sun_visibility = cloud_sunlight(v.world);
        let night_k = clamp(g.look.w * 1.25, 0.0, 1.0);
        // Keep night ambient tint gentle in linear space so street geometry reads cleanly under lamps.
        let tone_lin = mix(srgb_to_linear(g.tone.rgb), g.tone.rgb * 0.58, night_k * 0.65);
        let tone_lum = dot(tone_lin, vec3<f32>(0.2126, 0.7152, 0.0722));
        col_lin *= mix(tone_lin, vec3<f32>(tone_lum), 0.55 * night_k) * sun_visibility;
        if (ground && g.local_lights.z > 0.01 && wkind == 0) {
            col_lin *= mix(1.0, 0.68, clamp(g.local_lights.z, 0.0, 1.0));
        }
        // Subtle 3-term hemisphere ambient (sky zenith + horizon + warm ground bounce).
        if (g.look.z < 0.5 && wkind == 0 && g.hdr_clouds.w > 0.5) {
            let sky_hemi = sky_radiance(normalize(n + vec3<f32>(0.0, 0.0, 0.30)));
            let ground_bounce = mix(vec3<f32>(0.10, 0.09, 0.075), vec3<f32>(0.28, 0.24, 0.19), 1.0 - night_k)
                * clamp(1.0 - n.z, 0.0, 1.0) * 0.22;
            let hemi_mix = mix(ground_bounce, sky_hemi * 0.45, 0.5 + 0.5 * n.z);
            let ambient = (0.14 + 0.20 * max(0.0, 1.0 - l)) * select(0.55, 1.0, g.resolve.w > 0.5);
            col_lin = mix(col_lin, col_lin * (0.72 + hemi_mix * 1.45), ambient);
        }
        if (g.lightning.z > 0.002) {
            let intensity = flash_at(v.world) * (0.35 + 0.65 * max(n.z, 0.0));
            col_lin += material_lin * intensity * vec3<f32>(0.95, 1.45, 2.35);
        }
    }
    let raw_colour = rc;
    let wet_road = g.wx.y > 0.10 && (near(raw_colour, 108.0, 108.0, 120.0) || dress >= 2);
    let glazing = glow_amount < 0.12 && n.z < 0.68 && !emissive
        && (facade_glass > 0.45 || (finish == 0u
            && raw_colour.b > raw_colour.r + 0.10 && raw_colour.g > raw_colour.r + 0.045));
    // Microfacet GGX HDR specular highlights on water, wet asphalt, glass, and vehicle paint.
    if (!emissive && g.look.z < 0.5 && g.sun.z > 0.04) {
        let day_spec = smoothstep(0.04, 0.26, g.sun.z) * (1.0 - 0.85 * g.shade.w) * cloud_sunlight(v.world);
        let low_sun = 1.0 - smoothstep(0.08, 0.50, g.sun.z);
        let sun_spec_col = mix(vec3<f32>(1.65, 1.52, 1.32), vec3<f32>(2.4, 1.35, 0.68), low_sun);
        if (wkind > 0) {
            let spec = ggx_specular(n, view_dir, g.sun.xyz, 0.12, 0.04);
            col_lin += sun_spec_col * spec * day_spec * 0.85;
        } else if (wet_road) {
            let spec = ggx_specular(n, view_dir, g.sun.xyz, 0.18, 0.045);
            col_lin += sun_spec_col * spec * day_spec * g.wx.y * 0.55;
        } else if (glazing || window_pane) {
            let spec = ggx_specular(n, view_dir, g.sun.xyz, 0.14, 0.06);
            col_lin += sun_spec_col * spec * day_spec * 0.52;
        } else if (v.tint != 0u) {
            let spec = ggx_specular(n, view_dir, g.sun.xyz, 0.26, 0.04);
            col_lin += sun_spec_col * spec * day_spec * 0.28;
        }
    }
    if (!emissive && g.look.z < 0.5 && wet_road) {
        let wet_fresnel = 0.04 + 0.42 * pow(1.0 - max(dot(n, view_dir), 0.0), 4.0);
        let sky_ref = clamp(sky_radiance(reflect(-view_dir, n)), vec3<f32>(0.0), vec3<f32>(1.6));
        col_lin += sky_ref * wet_fresnel * g.wx.y * 0.28;
    }
    if (g.local_lights.z > 0.01 && g.look.z < 0.5 && !emissive) {
        let incoming = night_illumination(v.world, n);
        // True additive linear HDR illumination from streetlamps and headlights.
        col_lin += material_lin * incoming * 1.15;
        if (wet_road) {
            let wet_sheen = 0.14 + 0.55 * pow(1.0 - max(dot(n, view_dir), 0.0), 3.0);
            col_lin += incoming * wet_sheen * g.wx.y * 0.38;
        }
    }
    if (g.local_lights.z > 0.01 && g.look.z < 0.5 && !ground && n.z > 0.9 && v.world.z > 26.0
        && v.world.z - terrain_height(v.world.xy) > 34.0
        && hash2(vec2<i32>(floor(v.room_anchor.xy / 5.0))) < 0.55) {
        // Red aviation beacon on tall tower roofs, driven above 1.0 linear so HDR bloom halos it.
        let d = length(v.world.xy - v.room_anchor.xy);
        let size = max(1.6, g.screen.z * v.dist * 5.0);
        let phase = fract(g.screen.w * 0.55);
        let on = smoothstep(0.0, 0.06, phase) * (1.0 - smoothstep(0.42, 0.52, phase));
        let beacon = (1.0 - smoothstep(0.35 * size, size, d)) * on;
        if (beacon > 0.0) {
            glow = mix(glow, vec3<f32>(1.0, 0.12, 0.08), beacon);
            glow_amount = max(glow_amount, beacon * clamp(g.local_lights.z * 1.5, 0.0, 1.0));
        }
    }
    if (!emissive && g.look.z < 0.5) {
        // Purkinje shift at night: dim unlit colours desaturate cool while lamps stay warm.
        let night = smoothstep(0.08, 0.6, 1.0 - g.tone.r);
        let luma = dot(col_lin, vec3<f32>(0.2126, 0.7152, 0.0722));
        col_lin = mix(col_lin, vec3<f32>(luma) * vec3<f32>(0.80, 0.94, 1.24), night * 0.58);
        col_lin *= 1.0 - 0.34 * night * smoothstep(0.6, 0.95, n.z);
    }
    // Emissive lights, windows, lamps, and beacons exceed 1.0 in linear HDR so bloom halos them naturally.
    let glow_lin = srgb_to_linear(glow) * select(2.2, 3.6, g.local_lights.z > 0.15);
    col_lin = mix(col_lin, glow_lin, glow_amount) + glow_lin * glow_amount * 0.45;
    var o: FOut;
    let material = select(select(select(0u, 3u, glazing), 2u, wet_road), 1u, wkind > 0);
    o.colour = vec4<f32>(col_lin, 1.0);
    o.aux = vec4<u32>(bitcast<u32>(v.dist), (v.id & 0x00ffffffu) | packed_surface(n, material), 0u, 1u);
    return o;
}

// ---- edge pass ----

@group(1) @binding(0) var colour_tex: COLOUR_TEX_TYPE;
@group(1) @binding(1) var aux_tex: AUX_TEX_TYPE;

struct EOut {
    @builtin(position) clip: vec4<f32>,
};

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> EOut {
    var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    var o: EOut;
    o.clip = vec4<f32>(p[i], 0.0, 1.0);
    return o;
}

@group(0) @binding(3) var terrain_tex: texture_2d<f32>;
@group(0) @binding(4) var terrain_sampler: sampler;
@group(2) @binding(0) var fog_tex: texture_2d<f32>;
@group(2) @binding(1) var previous_frame: texture_2d<f32>;
@group(1) @binding(0) var current_frame: texture_2d<f32>;
@group(1) @binding(1) var bloom_tex: texture_2d<f32>;
@group(1) @binding(2) var bloom_sampler: sampler;

const EXEMPT: u32 = 16777215u;

fn aux_at(p: vec2<i32>, s: i32) -> vec2<f32> {
    let size = vec2<i32>(i32(g.screen.x), i32(g.screen.y));
    let q = clamp(p, vec2<i32>(0, 0), size - vec2<i32>(1, 1));
    let t = textureLoad(aux_tex, q, s);
    return vec2<f32>(bitcast<f32>(t.x), f32(t.y & 0x00ffffffu));
}

fn ray_for_pixel(pixel: vec2<f32>) -> vec3<f32> {
    let ndc = (pixel / g.screen.xy * 2.0 - 1.0) * vec2<f32>(1.0, -1.0);
    let q = g.inv_view_proj * vec4<f32>(ndc, 0.0, 1.0);
    return q.xyz - g.eye.xyz * q.w;
}

fn world_at(pixel: vec2<i32>, depth: f32) -> vec3<f32> {
    return g.eye.xyz + ray_for_pixel(vec2<f32>(pixel) + 0.5) * depth;
}

fn project_pixel(world: vec3<f32>) -> vec3<f32> {
    let clip = g.view_proj * vec4<f32>(world, 1.0);
    let uv = clip.xy / max(clip.w, 0.001) * vec2<f32>(0.5, -0.5) + 0.5;
    return vec3<f32>(uv * g.screen.xy, clip.w);
}

fn terrain_fog_profile(xy: vec2<f32>) -> vec2<f32> {
    let texel = g.terrain.w;
    let uv = clamp(xy * g.terrain.z, vec2<f32>(0.0), vec2<f32>(1.0));
    let heights = textureSampleLevel(terrain_tex, terrain_sampler,
        uv * (1.0 - texel) + 0.5 * texel, 0.0).rgb;
    // Filtering both bytes is equivalent to filtering their combined heights.
    let height = g.terrain.x + g.terrain.y * dot(heights.rg, vec2<f32>(256.0 / 257.0, 1.0 / 257.0));
    return vec2<f32>(height, heights.b);
}

fn terrain_height(xy: vec2<f32>) -> f32 {
    return terrain_fog_profile(xy).x;
}

struct Precipitation {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) opacity: f32,
    @location(2) @interpolate(flat) snow: f32,
};

@vertex
fn vs_precipitation(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> Precipitation {
    let column = instance / 12u;
    let cell = vec2<i32>(g.precipitation.zw) + vec2<i32>(i32(column % 36u), i32(column / 36u));
    let slot = i32(instance % 12u);
    let seed = cell * 12 + vec2<i32>(slot, slot * 17);
    let origin = (vec2<f32>(cell) + vec2<f32>(hash2(seed), hash2(seed + vec2<i32>(41, 29)))) * 12.0;
    let is_snow = slot >= 6;
    let local_weather = mix(1.0, 0.35 + 0.95 * storm_cell(origin), g.weather_flow.z);
    let strength = min(1.0, select(g.precipitation.x, g.precipitation.y, is_snow) * local_weather);
    let chance = hash2(seed + vec2<i32>(-52, 19));
    var o: Precipitation;
    o.clip = vec4<f32>(-2.0, -2.0, 0.0, 1.0);
    o.uv = vec2<f32>(0.0);
    o.opacity = 0.0;
    o.snow = f32(is_snow);
    let visible = smoothstep(chance, chance + 0.16, strength);
    if (visible <= 0.0) {
        return o;
    }

    let variation = hash2(seed + vec2<i32>(73, -13));
    let speed = select(17.0 + 13.0 * variation, 2.4 + 2.2 * variation, is_snow);
    let height = 54.0;
    let age = fract(g.screen.w * speed / height + hash2(seed + vec2<i32>(-17, 89)));
    let duration = age * height / speed;
    let gust = 1.0 + g.weather_flow.z * (storm_cell(origin + vec2<f32>(65.0, 18.0)) - 0.43) * 0.8;
    let wind = clamp(g.wx.zw, vec2<f32>(-18.0), vec2<f32>(18.0)) * select(0.62, 0.37, is_snow) * gust;
    let sway = vec2<f32>(sin(duration * 2.4 + variation * 14.0), cos(duration * 1.6)) * 0.75;
    let xy = origin + wind * duration + select(vec2<f32>(0.0), sway, is_snow);
    let ground = terrain_height(origin);
    let centre = vec3<f32>(xy, ground + (1.0 - age) * height);
    let q = g.view_proj * vec4<f32>(centre, 1.0);
    if (q.w <= g.eye.w) {
        return o;
    }

    let corner = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, 1.0), vec2<f32>(-1.0, 1.0)
    )[vertex];
    let metres_per_pixel = g.screen.z * q.w;
    let life = smoothstep(0.0, 0.12, age) * (1.0 - smoothstep(0.83, 1.0, age));
    let fade = 1.0 - smoothstep(0.45, 1.65, metres_per_pixel);
    o.clip = q;
    if (is_snow) {
        let radius = clamp((0.10 + 0.14 * variation) / metres_per_pixel, 0.48, 2.0);
        o.clip.x += corner.x * radius * q.w * 2.0 / g.screen.x;
        o.clip.y += corner.y * radius * q.w * 2.0 / g.screen.y;
        o.opacity = 0.75 * life * fade * visible;
    } else {
        let tail = centre + vec3<f32>(-wind / speed, 1.0) * (0.46 + variation * 0.54);
        let end = g.view_proj * vec4<f32>(tail, 1.0);
        let axis = (end.xy / end.w - q.xy / q.w) * g.screen.xy;
        let perp = normalize(vec2<f32>(axis.y, -axis.x) + vec2<f32>(0.0001, 0.0));
        o.clip = mix(q, end, corner.y * 0.5 + 0.5);
        let spread = clamp(0.045 / metres_per_pixel, 0.36, 1.1);
        let offset = perp * corner.x * spread * 2.0 * o.clip.w / g.screen.xy;
        o.clip.x += offset.x;
        o.clip.y += offset.y;
        o.opacity = 0.56 * life * fade * visible;
    }
    o.uv = corner;
    return o;
}

@fragment
fn fs_precipitation(p: Precipitation) -> FOut {
    let flake = 1.0 - smoothstep(0.3, 1.0, length(p.uv));
    let streak = (1.0 - smoothstep(0.06, 1.0, abs(p.uv.x))) *
        (1.0 - smoothstep(0.05, 1.0, p.uv.y));
    let colour = mix(vec3<f32>(0.65, 0.75, 0.86), vec3<f32>(0.88, 0.92, 0.98), p.snow);
    var out: FOut;
    out.colour = vec4<f32>(srgb_to_linear(colour * mix(g.tone.rgb, vec3<f32>(1.0), 0.43)),
        p.opacity * mix(streak, flake, p.snow));
    out.aux = vec4<u32>(0u);
    return out;
}

// Trace from the camera toward terrain. Midpoints are stable in world space as
// the camera moves, and each sample contributes only the light still visible.
fn low_fog(eye: vec3<f32>, dir: vec3<f32>, limit: f32, coarse: bool) -> vec2<f32> {
    let depth = min(limit, mix(104.0, 180.0, g.fog.w));
    let ground = eye + dir * limit;
    let drift = vec2<f32>(0.42, 0.18) * g.screen.w + g.weather_flow.xy * 0.4;
    let wind = clamp(g.wx.zw, vec2<f32>(-9.0), vec2<f32>(9.0));
    let count = select(select(8, 15, g.resolve.w > 0.5), 5, coarse);
    var start = depth;
    var remaining = 1.0;
    var centroid = vec3<f32>(0.0);
    var shafts = 0.0;
    var checked = 0.0;
    let daylight = smoothstep(0.015, 0.29, g.sun.z);
    for (var i = 0; i < count && remaining > 0.005; i++) {
        let u = 1.0 - f32(i + 1) / f32(count);
        let end = depth * (0.10 * u + 0.90 * u * u);
        let point = ground - dir * ((start + end) * 0.5);
        let ground_profile = terrain_fog_profile(point.xy);
        let above = point.z - ground_profile.x;
        if (above >= 0.0 && above < 50.0) {
            let pool = smoothstep(0.0, 1.0, ground_profile.y);
            let flow = point.xy - drift - wind * (2.0 + 0.19 * above);
            let front = vnoise(flow * 0.0105);
            let curl_pos = vec3<f32>(flow + above * vec2<f32>(0.36, -0.28),
                above * 1.45 - g.screen.w * 0.47);
            let curls = textureSampleLevel(cloud_tex, cloud_sampler, curl_pos / 161.0, 0.0).r;
            let billow = smoothstep(0.29, 0.69, front * 0.65 + curls * 0.35);
            let ceiling = 4.0 + (7.0 + 31.0 * pool) * billow * g.fog.w;
            // the top of the mist thins out gradually, so it never cuts a building in a flat sheet
            let rise = clamp(above / (ceiling * 1.9), 0.0, 1.0);
            let layer = (1.0 - rise) * (1.0 - rise) * (1.0 - smoothstep(26.0, 31.5, above));
            // and it thins as the camera gets close (never to nothing: street level keeps its mist), so
            // what the player built is always in view
            let clear = mix(0.4, 1.0, smoothstep(70.0, 460.0, distance(point, eye)));
            let density = layer * clear * billow * mix(0.48, 1.15, pool) * g.fog.w * 0.19;
            let scatter = remaining * (1.0 - exp(-density * (start - end)));
            remaining -= scatter;
            centroid += point * scatter;
            if (!coarse && g.resolve.w > 0.5 && daylight > 0.01 && (i % 5) == 0 && scatter > 0.003) {
                let normal = vec3<f32>(0.0, 0.0, 1.0);
                shafts += scatter * lit(point, normal) * cloud_sunlight(point);
                checked += scatter;
            }
        }
        start = end;
    }
    let opacity = 1.0 - remaining;
    if (opacity < 0.001) {
        return vec2<f32>(0.0);
    }
    let point = centroid / opacity;
    var direct = 0.0;
    if (daylight > 0.001) {
        let forward = pow(max(0.0, dot(dir, g.sun.xyz)), 5.0);
        let centre = lit(point, vec3<f32>(0.0, 0.0, 1.0)) * cloud_sunlight(point);
        let sunlight = mix(centre, shafts / max(0.001, checked), smoothstep(0.015, 0.08, checked) * 0.85);
        direct = sunlight * daylight * (0.39 + 0.61 * forward);
    }
    if (g.local_lights.z > 0.02) {
        let lamps = night_illumination(point, vec3<f32>(0.0, 0.0, 1.0));
        direct += min(0.74, dot(lamps, vec3<f32>(0.29, 0.57, 0.14))) * (1.0 - daylight);
    }
    return vec2<f32>(opacity, opacity * direct);
}

fn cloud_volume(eye: vec3<f32>, dir: vec3<f32>, limit: f32, pixel: vec2<f32>, coarse: bool) -> vec2<f32> {
    let tier = g.hdr_clouds.x;
    if (tier < 0.5) {
        return vec2<f32>(0.0);
    }
    let base = cloud_base();
    let thickness = cloud_thickness();
    let top = base + thickness;
    var start = 0.0;
    var end = limit;
    if (abs(dir.z) > 0.001) {
        let a = (base - eye.z) / dir.z;
        let b = (top - eye.z) / dir.z;
        start = max(0.0, min(a, b));
        end = min(end, min(max(a, b), start + 2900.0));
    } else if (eye.z < base || eye.z > top) {
        return vec2<f32>(0.0);
    } else {
        end = min(end, 2900.0);
    }
    let span = end - start;
    if (span <= 0.0) {
        return vec2<f32>(0.0);
    }
    let ultra = tier >= 2.5 || g.resolve.w > 0.5;
    let standard_only = tier < 1.5;
    let nominal = select(select(22, 36, ultra), 14, standard_only);
    let grazing = min(select(select(34, 52, ultra), 20, standard_only), i32(ceil(span / 18.0)));
    let budget = select(max(nominal, grazing), 10, coarse);
    let step_size = span / f32(budget);
    let detail = select(select(1.0 - smoothstep(14.0, 34.0, step_size), 0.35, standard_only), 0.0, coarse);
    // Temporal interleaved gradient noise removes banding while keeping iOS step counts fast.
    let temporal_shift = fract(g.screen.w * 0.618034) * 1.37;
    let phase = ign(floor(pixel / g.resolve.z) + vec2<f32>(temporal_shift * 29.0, temporal_shift * 17.0));
    let jitter_range = 0.95;

    var previous_distance = start;
    var previous = 0.0;
    var transmission = 1.0;
    var sunlight = 0.0;
    let day = smoothstep(0.02, 0.34, g.sun.z);
    let cos_theta = dot(dir, g.sun.xyz);
    // Dual-lobe Henyey-Greenstein: bright forward silver-lining + subtle backscatter.
    let phase_fn = mix(hg_phase(cos_theta, -0.28), hg_phase(cos_theta, 0.72), 0.72) * 3.1;
    let sun_steps = select(select(2, 4, ultra), 1, coarse || standard_only);

    for (var i = 0; i <= budget; i++) {
        let jitter = fract(phase + f32(i) * 0.618034);
        let distance = select(start + step_size * (f32(i) + 0.5 + (jitter - 0.5) * jitter_range), end, i == budget);
        let interval = distance - previous_distance;
        let point = eye + dir * distance;
        let density = cloud_density(point, detail);
        let smooth_density = (previous + density) * 0.5;
        let light_point = point - dir * interval * (previous / max(0.001, previous + density));
        previous = density;
        previous_distance = distance;
        if (smooth_density < 0.003) {
            continue;
        }
        let optical_depth = smooth_density * interval * 0.048 * smoothstep(14.0, 100.0, distance);
        let scatter = transmission * (1.0 - exp(-optical_depth));
        transmission -= scatter;
        if (g.lightning.z > 0.002) {
            // Thunderhead cores scatter lightning internally with optical-depth and height weighting.
            let bolt_h = clamp((light_point.z - base) / thickness, 0.0, 1.0);
            let core_boost = 0.65 + 1.45 * smoothstep(0.05, 0.72, smooth_density) * (1.0 - 0.35 * bolt_h);
            sunlight += scatter * flash_at(light_point) * 2.85 * core_boost;
        }
        if (day > 0.0) {
            // Multi-octave Beer-Powder integration toward the sun for realistic bright crowns and dark bases.
            var sun_od = smooth_density * 0.42;
            var step_len = 16.0;
            for (var s = 0; s < sun_steps; s++) {
                let sp = light_point + g.sun.xyz * step_len;
                sun_od += cloud_density(sp, 0.0) * step_len * 0.055;
                step_len *= 2.05;
            }
            let powder = 1.0 - exp(-sun_od * 2.0);
            let direct = exp(-sun_od) * (0.65 + 1.05 * powder) * phase_fn;
            // Energy-conserving multi-scatter approximation keeps cumulus crowns crisp white and bases sculpted.
            let multi = (exp(-sun_od * 0.36) * 0.45 + exp(-sun_od * 0.14) * 0.22);
            let height_t = clamp((light_point.z - base) / thickness, 0.0, 1.0);
            let ambient = mix(0.08, 0.28, height_t);
            sunlight += scatter * (direct + multi + ambient) * day;
        }
        if (transmission < 0.004) {
            break;
        }
    }
    return vec2<f32>(1.0 - transmission, sunlight) * smoothstep(0.08, 0.30, g.shade.w);
}

fn atmosphere(pixel: vec2<f32>, depth: f32, coarse: bool) -> vec3<f32> {
    let ray = ray_for_pixel(pixel);
    let ray_length = length(ray);
    let dir = ray / ray_length;
    let surface = depth <= 100000.0 && depth > g.eye.w;
    let limit = select(90000.0, depth * ray_length, surface);
    var fog = vec2<f32>(0.0);
    let fog_view = smoothstep(14.0, 34.0, g.eye.w);
    if (g.fog.w > 0.005 && surface && fog_view > 0.0) {
        fog = low_fog(g.eye.xyz, dir, limit, coarse) * fog_view;
    }
    var cloud = vec2<f32>(0.0);
    // Leave the streets clear at inspection scale. Sky rays keep overhead clouds.
    let cloud_view = select(1.0, smoothstep(26.0, 72.0, g.eye.w), surface);
    if (g.hdr_clouds.x > 0.5 && g.shade.w > 0.08 && cloud_view > 0.0) {
        cloud = cloud_volume(g.eye.xyz, dir, limit, pixel, coarse);
        if (surface && g.weather_flow.z > 0.02) {
            let distant = smoothstep(1350.0, 2600.0, limit);
            let thick = smoothstep(0.43, 0.91, g.shade.w);
            cloud *= 1.0 - thick * (0.18 + 0.33 * g.weather_flow.z) * (1.0 - distant);
        }
        cloud *= cloud_view;
        if (surface) {
            cloud *= mix(0.2, 1.0, smoothstep(260.0, 1150.0, limit));
        }
    }
    return vec3<f32>(fog.x, fog.y * (1.0 - cloud.x) * 0.68 + cloud.y * 1.15, cloud.x);
}

@fragment
fn fs_fog(e: EOut) -> @location(0) vec4<f32> {
    let pixel = min(e.clip.xy * g.resolve.z, g.screen.xy - 0.5);
    // Match the ray to the middle of its footprint at standard resolution.
    let depth = aux_at(vec2<i32>(pixel), 0).x;
    let volume = atmosphere(pixel, depth, false);
    return vec4<f32>(volume, min(depth, 65504.0));
}

fn atmosphere_at(pixel: vec2<f32>, depth: f32) -> vec3<f32> {
    let uv = pixel / g.resolve.z - 0.5;
    let base = vec2<i32>(floor(uv));
    let f = fract(uv);
    let bound = vec2<i32>(textureDimensions(fog_tex)) - vec2<i32>(1);
    let comparable_depth = min(depth, 65504.0);
    let tol = 1.5 + comparable_depth * 0.012;
    var result = vec3<f32>(0.0);
    var weights = 0.0;
    for (var y = 0; y <= 1; y++) {
        for (var x = 0; x <= 1; x++) {
            let offset = vec2<i32>(x, y);
            let tap = textureLoad(fog_tex, clamp(base + offset, vec2<i32>(0), bound), 0);
            let spatial = 1.0 - abs(f - vec2<f32>(offset));
            let weight = spatial.x * spatial.y
                * (1.0 - smoothstep(tol, 2.0 * tol, abs(tap.a - comparable_depth)));
            result += tap.rgb * weight;
            weights += weight;
        }
    }
    if (weights < 0.0001) {
        // Geometry edges without a matching low-resolution depth still need
        // their own occlusion, but should never run another full-quality march.
        return atmosphere(pixel, depth, true);
    }
    return result / weights;
}

// True when this pixel is on the near side of a face change: one pixel wide ink line.
fn ink_at(p: vec2<i32>, s: i32) -> bool {
    let a = aux_at(p, s);
    let ida = u32(a.y);
    if (ida == EXEMPT) {
        return false;
    }
    let tol = 0.002 * a.x + 0.05;
    var offs = array<vec2<i32>, 4>(vec2<i32>(1, 0), vec2<i32>(-1, 0), vec2<i32>(0, 1), vec2<i32>(0, -1));
    for (var i = 0; i < 4; i = i + 1) {
        let b = aux_at(p + offs[i], s);
        let idb = u32(b.y);
        if (idb == ida || idb == EXEMPT) {
            continue;
        }
        if (a.x < b.x - tol) {
            return true;
        }
        if (abs(a.x - b.x) <= tol && ida > idb) {
            return true;
        }
    }
    return false;
}

// Contact shade: ground within about a metre of something standing on it (a wall, a trunk, a
// fence) gets one darker, cooler step. Looks at four neighbours of the first sample only.
fn contact(p: vec2<i32>, px: f32, a: vec2<f32>) -> f32 {
    if (u32(a.y) != 0u) {
        return 1.0;
    }
    let r = i32(clamp(0.9 / max(px, 0.02), 1.0, 4.0));
    var offs = array<vec2<i32>, 4>(vec2<i32>(r, 0), vec2<i32>(-r, 0), vec2<i32>(0, r), vec2<i32>(0, -r));
    let tol = 0.004 * a.x + 0.3;
    for (var i = 0; i < 4; i = i + 1) {
        let b = aux_at(p + offs[i], 0);
        let idb = u32(b.y);
        // a real object (not ground, not flat paint) that is close to the ground point in depth
        if (idb != 0u && idb != EXEMPT && abs(b.x - a.x) < 2.5 + tol) {
            return 0.80;
        }
    }
    return 1.0;
}

fn lightning_segment(pixel: vec2<f32>, depth: f32, a: vec3<f32>, b: vec3<f32>, width: f32) -> f32 {
    if (min(a.z, b.z) <= g.eye.w) {
        return 0.0;
    }
    let edge = b.xy - a.xy;
    let t = clamp(dot(pixel - a.xy, edge) / max(0.03, dot(edge, edge)), 0.0, 1.0);
    let z = 1.0 / mix(1.0 / a.z, 1.0 / b.z, t);
    let distance = length(pixel - mix(a.xy, b.xy, t));
    let visible = smoothstep(-0.2, 3.0, depth - z);
    return (1.0 - smoothstep(width * 0.28, width * 1.37, distance)) * visible;
}

fn lightning_bolt(p: vec2<i32>, depth: f32) -> f32 {
    let xy = g.lightning.xy;
    let seed = vec2<i32>(floor(xy * 0.16));
    let ground = terrain_height(xy);
    let top = max(ground + 85.0, cloud_base() + cloud_thickness() * 0.37);
    let bottom = project_pixel(vec3<f32>(xy, ground + 0.3));
    let head = project_pixel(vec3<f32>(xy, top));
    let pixel = vec2<f32>(p) + 0.5;
    if (any(pixel < min(head.xy, bottom.xy) - 0.22 * g.screen.y)
        || any(pixel > max(head.xy, bottom.xy) + 0.22 * g.screen.y)) {
        return 0.0;
    }
    let width = max(1.0, 0.0021 * g.screen.y);
    var brightness = 0.0;
    var start = bottom;
    for (var i = 1; i <= 8; i++) {
        let t = f32(i) * 0.125;
        let jitter = vec2<f32>(hash2(seed + vec2<i32>(i, 16)), hash2(seed + vec2<i32>(9, i))) - 0.5;
        let point = vec3<f32>(xy + jitter * 31.0 * sin(t * 3.14159), mix(ground, top, t));
        let end = project_pixel(point);
        brightness = max(brightness, lightning_segment(pixel, depth, start, end, width));
        if ((i == 4) || (i == 6)) {
            let direction = select(-1.0, 1.0, i == 6);
            let elbow = project_pixel(point + vec3<f32>(direction * 15.0, 8.0, -11.0));
            let fork = project_pixel(point + vec3<f32>(direction * 27.0, 13.0, -29.0));
            brightness = max(brightness, 0.60 * lightning_segment(pixel, depth, end, elbow, width * 0.66));
            brightness = max(brightness, 0.48 * lightning_segment(pixel, depth, elbow, fork, width * 0.55));
        }
        start = end;
    }
    return brightness * g.lightning.z;
}

fn near_geometry_light(p: vec2<i32>, centre: vec2<f32>) -> f32 {
    let footprint = centre.x * g.screen.z;
    let contact = 1.0 - smoothstep(1.6, 4.2, footprint);
    if (contact <= 0.0 || centre.x > 100000.0) {
        return 1.0;
    }
    let point = world_at(p, centre.x);
    let value = textureLoad(aux_tex, p, 0).y;
    let normal = surface_normal(value);
    // two rings: about a metre and a half for creases, and about four metres for the soft
    // shade that gathers at the foot of a wall and between close buildings
    let radius = clamp(1.5 / max(footprint, 0.03), 1.5, 14.0);
    let bounds = vec2<i32>(g.screen.xy) - vec2<i32>(1);
    let directions = array<vec2<f32>, 8>(
        vec2<f32>(1.0, 0.0), vec2<f32>(-1.0, 0.0), vec2<f32>(0.0, 1.0), vec2<f32>(0.0, -1.0),
        vec2<f32>(0.71, 0.71), vec2<f32>(-0.71, 0.71), vec2<f32>(0.71, -0.71), vec2<f32>(-0.71, -0.71));
    var blocked = 0.0;
    for (var i = 0; i < 8; i++) {
        let reach = select(1.0, 2.7, i >= 4);
        let q = clamp(p + vec2<i32>(directions[i] * radius * reach), vec2<i32>(0), bounds);
        let sample = aux_at(q, 0);
        if (sample.x > 100000.0 || abs(sample.x - centre.x) > 16.0) {
            continue;
        }
        let offset = world_at(q, sample.x) - point;
        let distance = length(offset);
        let elevation = dot(normal, offset / max(0.01, distance));
        blocked += smoothstep(0.10, 0.70, elevation) * (1.0 - smoothstep(2.0, 11.0, distance));
    }
    var shade = 0.0;
    if (g.resolve.w > 0.5 && g.sun.z > 0.12 && dot(normal, g.sun.xyz) > 0.13) {
        for (var i = 1; i <= 4; i++) {
            let ray = point + normal * 0.25 + g.sun.xyz * (0.62 * f32(i));
            let q = project_pixel(ray);
            if (any(q.xy < vec2<f32>(0.0)) || any(q.xy > vec2<f32>(bounds))) {
                break;
            }
            let hit = aux_at(vec2<i32>(q.xy), 0);
            let gap = q.z - hit.x;
            if (hit.y != centre.y && gap > 0.12 && gap < 1.2) {
                shade = 0.14 * smoothstep(0.12, 0.3, g.sun.z);
                break;
            }
        }
    }
    return 1.0 - (min(0.58, blocked * 0.125) + shade) * contact;
}

// Broad contact shade for nearby streets. World-distance checks reject sky,
// distant surfaces and samples outside the frame instead of stretching the edges.
fn wide_occlusion(p: vec2<i32>, centre: vec2<f32>) -> f32 {
    let footprint = max(centre.x * g.screen.z, 0.02);
    let visible = 1.0 - smoothstep(0.95, mix(3.8, 2.55, g.wx.x), footprint);
    if (g.seasons.y < 0.5 || visible <= 0.0 || centre.x > 100000.0) {
        return 1.0;
    }
    let normal = surface_normal(textureLoad(aux_tex, p, 0).y);
    let point = world_at(p, centre.x);
    let bounds = vec2<i32>(g.screen.xy) - vec2<i32>(1);
    let offsets = array<vec2<f32>, 8>(
        vec2<f32>(14.0, 4.0), vec2<f32>(-14.0, -4.0),
        vec2<f32>(-4.0, 14.0), vec2<f32>(4.0, -14.0),
        vec2<f32>(17.0, 17.0), vec2<f32>(-17.0, -17.0),
        vec2<f32>(-17.0, 17.0), vec2<f32>(17.0, -17.0));
    var blocked = 0.0;
    for (var i = 0; i < 8; i++) {
        let q = p + vec2<i32>(offsets[i] / footprint);
        if (any(q < vec2<i32>(0)) || any(q > bounds)) {
            continue;
        }
        let sample = aux_at(q, 0);
        if (sample.x > 100000.0 || abs(sample.x - centre.x) > 58.0) {
            continue;
        }
        let w = world_at(q, sample.x);
        let dz = w.z - point.z;
        let run = max(length(w.xy - point.xy), 2.0);
        blocked += smoothstep(0.30, 1.5, dz / run) * smoothstep(3.0, 9.0, dz);
    }
    let strength = (0.5 + 0.5 * max(normal.z, 0.0)) * visible;
    return 1.0 - min(0.46, blocked * 0.20) * strength;
}

// Light thrown onto the ground by lit windows and shopfronts beside it, taken from the lit
// pixels around a ground pixel at night.
fn window_spill(p: vec2<i32>, centre: vec2<f32>) -> vec3<f32> {
    let footprint = max(centre.x * g.screen.z, 0.03);
    if (footprint > 1.5 || centre.x > 100000.0) {
        return vec3<f32>(0.0);
    }
    let bounds = vec2<i32>(g.screen.xy) - vec2<i32>(1);
    var spill = vec3<f32>(0.0);
    for (var i = 0; i < 8; i++) {
        let a = f32(i) * 0.7854 + 0.2;
        let metres = select(3.0, 7.5, (i & 1) == 1);
        let q = clamp(p + vec2<i32>(vec2<f32>(cos(a), -sin(a)) * metres / footprint), vec2<i32>(0), bounds);
        let sample = aux_at(q, 0);
        if (sample.y < 0.5 || abs(sample.x - centre.x) > 14.0) {
            continue;
        }
        let c = textureLoad(colour_tex, q, 0).rgb;
        let peak = max(c.r, max(c.g, c.b));
        let warm = smoothstep(0.0, 0.25, c.r - c.b);
        spill += vec3<f32>(1.0, 0.76, 0.46) * smoothstep(0.55, 0.95, peak) * warm
            * (1.0 - 0.35 * f32(i & 1));
    }
    return spill * 0.11;
}

fn temporal_colour(colour: vec3<f32>, p: vec2<i32>, depth: f32, volume: f32) -> vec3<f32> {
    if (g.temporal.x < 0.01 || depth > 65000.0 || volume > 0.7) {
        return colour;
    }
    let world = world_at(p, depth);
    let q = g.previous_view_proj * vec4<f32>(world, 1.0);
    let uv = q.xy / max(0.001, q.w) * vec2<f32>(0.5, -0.5) + 0.5;
    if (q.w < g.eye.w || any(uv < vec2<f32>(0.002)) || any(uv > vec2<f32>(0.998))) {
        return colour;
    }
    let previous = textureLoad(previous_frame, vec2<i32>(uv * g.screen.xy), 0);
    if (abs(previous.a - q.w) > max(0.55, q.w * 0.008)) {
        return colour;
    }
    let limit = vec2<i32>(g.screen.xy) - vec2<i32>(1);
    var low = colour;
    var high = colour;
    let offsets = array<vec2<i32>, 4>(vec2<i32>(-1, 0), vec2<i32>(1, 0), vec2<i32>(0, -1), vec2<i32>(0, 1));
    for (var i = 0; i < 4; i++) {
        let sample = textureLoad(colour_tex, clamp(p + offsets[i], vec2<i32>(0), limit), 0).rgb;
        low = min(low, sample);
        high = max(high, sample);
    }
    let clipped = clamp(previous.rgb, low - 0.020, high + 0.020);
    let change = length(clipped - colour);
    let weight = g.temporal.x * (1.0 - smoothstep(0.13, 0.55, change)) * (1.0 - smoothstep(0.03, 0.7, volume));
    return mix(colour, clipped, weight);
}

fn screen_reflection(colour: vec3<f32>, p: vec2<i32>, depth: f32) -> vec3<f32> {
    let value = textureLoad(aux_tex, p, 0).y;
    let material = value >> 30u;
    if (material == 0u || depth > 1700.0 || (material == 2u && g.wx.y <= 0.005)) {
        return colour;
    }
    let point = world_at(p, depth);
    let normal = select(surface_normal(value), vec3<f32>(0.0, 0.0, 1.0), material == 2u);
    let view = normalize(g.eye.xyz - point);
    let reflected = reflect(-view, normal);
    let surface_id = value & 0x00ffffffu;
    let shape = 0.16 + 0.84 * pow(1.0 - max(dot(view, normal), 0.0), 3.0);
    let strength = select(0.28, 0.22 * g.wx.y, material == 2u) * shape;
    let probe = nearby_radiance(point, reflected);
    let fallback = mix(colour, probe, strength * select(0.34, 0.77, material == 3u));
    var previous = -1.0;
    for (var i = 0; i < 16; i++) {
        let t = f32(i + 1);
        let q = project_pixel(point + normal * 0.42 + reflected * (t * 1.4 + t * t * 0.46));
        if (q.z <= g.eye.w || any(q.xy < vec2<f32>(1.0)) || any(q.xy >= g.screen.xy - 1.0)) {
            break;
        }
        let pos = vec2<i32>(q.xy);
        let depth_id = aux_at(pos, 0);
        let gap = q.z - depth_id.x;
        let thickness = 0.8 + t * 0.55;
        if (depth_id.x < 100000.0 && gap > 0.0 && gap < thickness && previous <= 0.0
            && u32(depth_id.y) != surface_id) {
            let uv = q.xy / g.screen.xy;
            let edge = min(min(uv.x, uv.y), min(1.0 - uv.x, 1.0 - uv.y));
            let weight = strength * smoothstep(0.0, 0.13, edge) * (1.0 - t / 18.0);
            return mix(fallback, textureLoad(colour_tex, pos, 0).rgb, weight);
        }
        previous = gap;
    }
    return fallback;
}

fn aerial_perspective(colour: vec3<f32>, p: vec2<i32>, depth: f32) -> vec3<f32> {
    if (depth <= 210.0 || depth > 100000.0) {
        return colour;
    }
    let ray = normalize(ray_for_pixel(vec2<f32>(p) + 0.5));
    var drift = 0.0;
    if (g.weather_flow.z > 0.01) {
        drift = g.weather_flow.z * storm_cell(world_at(p, depth).xy);
    }
    let extinction = 0.00014 + 0.00027 * g.shade.w + 0.00039 * drift;
    let opacity = (1.0 - exp(-max(0.0, depth - 210.0) * extinction)) * 0.68;
    let sky = sky_radiance(vec3<f32>(ray.xy, abs(ray.z) * 0.3));
    return mix(colour, sky * mix(srgb_to_linear(g.tone.rgb), vec3<f32>(1.0), 0.35), opacity);
}

// Whether the sun reaches a point in the air: the shadow map without any surface offset.
fn sun_reaches(world: vec3<f32>) -> f32 {
    let c = g.light_vp * vec4<f32>(world, 1.0);
    let uv = vec2<f32>(c.x * 0.5 + 0.5, 0.5 - c.y * 0.5);
    if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0 || c.z > 1.0) {
        return 1.0;
    }
    return textureSampleCompareLevel(shadow_tex, shadow_cmp, uv, c.z - g.shade.y);
}

// Sun shafts: the air between the eye and the surface is lit where the sun reaches it and
// dark behind buildings, trees, hills and clouds. Sunlit air glows a little and shaded air
// dims a little, so beams show without a veil over the whole picture. Strongest with a low
// sun and damp air.
fn sun_shafts(colour: vec3<f32>, p: vec2<i32>, depth: f32) -> vec3<f32> {
    // Bright, clear midday has almost no visible beams.
    let haze = 1.0 - smoothstep(0.43, 0.66, g.sun.z) * (1.0 - smoothstep(0.02, 0.22, g.fog.w));
    if (haze <= 0.0) {
        return colour;
    }
    let low = 1.0 - smoothstep(0.16, 0.66, g.sun.z);
    // by day only (at night the light vector is the moon's), and only while the shadow pass
    // is drawing: under heavy cloud it stops and the map would be stale
    let daylight = 1.0 - smoothstep(0.02, 0.22, g.tone.w);
    let strength = (0.16 + 0.84 * low) * smoothstep(0.015, 0.14, g.sun.z)
        * (1.0 - 0.75 * g.shade.w) * (1.0 + 1.6 * g.fog.w) * daylight * haze;
    if (strength < 0.02 || g.shade.x >= 0.985) {
        return colour;
    }
    let ray = ray_for_pixel(vec2<f32>(p) + 0.5);
    let reach = min(depth, 2400.0);
    // Interleaved noise spreads the samples so wisps blend between the steps.
    let dither = fract(52.9829189 * fract(dot(vec2<f32>(p), vec2<f32>(0.06711056, 0.00583715))));
    var lit_air = 0.0;
    var weight = 0.0;
    for (var i = 0; i < 5; i++) {
        let t = (f32(i) + dither) / 5.0;
        let at = g.eye.xyz + ray * (reach * t);
        // the air is thicker near the ground
        let thick = exp(-max(0.0, at.z - terrain_height(at.xy)) / 48.0);
        lit_air += sun_reaches(at) * cloud_sunlight(at) * thick;
        weight += thick;
    }
    let air = weight / 5.0;
    let sunlit = lit_air / max(weight, 0.001);
    let toward = max(0.0, dot(normalize(ray), g.sun.xyz));
    let mie_lobe = clamp(hg_phase(toward, 0.58) * 1.45, 0.0, 2.2);
    let amount = (1.0 - exp(-reach * 0.0042 * air)) * strength * (0.36 + 0.95 * toward * toward + 0.45 * mie_lobe);
    let beam = mix(vec3<f32>(1.25, 1.06, 0.80), vec3<f32>(2.08, 0.74, 0.26), low);
    let dimmed = colour * (1.0 - 0.58 * amount * (1.0 - sunlit));
    // open, clear air glows only faintly: the light gathers where there is mist or where
    // something stands in the beam, so ordinary play is not veiled
    let presence = 0.22 + 0.78 * min(1.0, g.fog.w * 8.0 + (1.0 - sunlit) * 3.0);
    return dimmed + beam * amount * sunlit * 0.30 * presence;
}

// Physical Rayleigh + Mie sky dome in linear HDR, with sun disc, moon glow, stars, and high cirrus.
fn sky_dome(p: vec2<i32>) -> vec3<f32> {
    let ray = normalize(ray_for_pixel(vec2<f32>(p) + 0.5));
    let up = normalize(vec3<f32>(ray.xy, max(ray.z, 0.0) + 0.015));
    var sky = sky_radiance(up);
    let day = smoothstep(-0.10, 0.28, g.sun.z) * (1.0 - smoothstep(0.06, 0.45, g.tone.w));
    let low = (1.0 - smoothstep(0.04, 0.46, g.sun.z)) * day;
    let toward = max(0.0, dot(ray, g.sun.xyz));
    let clear = 1.0 - 0.85 * g.shade.w;
    if (g.hdr_clouds.w > 0.5) {
        let horizon = 1.0 - smoothstep(0.0, 0.26, max(ray.z, 0.0));
        let horizon_haze = mix(vec3<f32>(0.025, 0.038, 0.072), vec3<f32>(0.48, 0.60, 0.72), day)
            + vec3<f32>(0.85, 0.28, 0.05) * low * (0.3 + 0.9 * toward * toward);
        sky = mix(sky, horizon_haze, horizon * 0.65);
        // High-luminance HDR sun disc & Mie aureole (blooms smoothly through AgX).
        let sun_disc = smoothstep(0.99935, 0.99972, toward);
        let sun_col = mix(vec3<f32>(1.0, 0.93, 0.78), vec3<f32>(1.8, 0.58, 0.18), low);
        sky += sun_col * (pow(toward, 12.0) * 0.20 + pow(toward, 180.0) * 0.85 + sun_disc * 6.5)
            * day * clear;
        // Moon glow & crisp deterministic stars on clear nights.
        let night = smoothstep(0.18, 0.75, g.tone.w) * clear;
        if (night > 0.01) {
            let moon_dir = normalize(vec3<f32>(-g.sun.x, -g.sun.y, max(0.28, abs(g.sun.z))));
            let moon_dot = max(0.0, dot(ray, moon_dir));
            let moon_disc = smoothstep(0.9991, 0.9995, moon_dot);
            sky += vec3<f32>(0.72, 0.82, 1.05) * (pow(moon_dot, 48.0) * 0.12 + moon_disc * 2.2) * night;
            sky += vec3<f32>(0.88, 0.92, 1.0) * starfield(ray) * night * 1.1;
        }
        sky += cloud_cirrus(g.eye.xyz, ray);
    }
    return sky * mix(srgb_to_linear(g.tone.rgb), vec3<f32>(1.0), 0.52);
}

fn tilt_focus(colour: vec3<f32>, p: vec2<i32>) -> vec3<f32> {
    let y = (f32(p.y) + 0.5) / g.screen.y;
    let blur = smoothstep(0.24, 0.49, abs(y - 0.48));
    if (blur < 0.02) {
        return colour;
    }
    let size = vec2<i32>(g.screen.xy) - vec2<i32>(1);
    let radius = i32(round(clamp(g.screen.y * 0.004, 1.0, 5.0) * blur));
    let step = max(radius, 1);
    var blur_colour = colour * 0.28;
    let offsets = array<vec2<i32>, 6>(vec2<i32>(-2, 0), vec2<i32>(2, 0),
        vec2<i32>(-1, -1), vec2<i32>(1, -1), vec2<i32>(-1, 1), vec2<i32>(1, 1));
    for (var i = 0; i < 6; i++) {
        let q = clamp(p + offsets[i] * step, vec2<i32>(0), size);
        blur_colour += textureLoad(colour_tex, q, 0).rgb * 0.12;
    }
    return mix(colour, blur_colour, blur * 0.74);
}

@fragment
fn fs_edge(e: EOut) -> @location(0) vec4<f32> {
    let pixel = e.clip.xy;
    let p = min(vec2<i32>(pixel), vec2<i32>(g.screen.xy) - vec2<i32>(1));
    var acc = vec3<f32>(0.0);
    if (g.look.z > 0.5) {
        for (var s = 0; s < SAMPLE_COUNT; s = s + 1) {
            acc += textureLoad(colour_tex, p, s).rgb;
        }
        return vec4<f32>(acc / f32(SAMPLE_COUNT), 1.0);
    }
    // ink thins out as a pixel covers more of the world: a one pixel line from about half a
    // metre a pixel, none from a metre and a half (whole-town views keep their roof colours)
    let centre = aux_at(p, 0);
    let px = g.screen.z * centre.x;
    let inked = px < 1.5;
    var ao = 1.0;
    if (inked && g.seasons.z > 0.0) {
        ao = mix(1.0, contact(p, px, centre), g.seasons.z);
    }
    for (var s = 0; s < SAMPLE_COUNT; s = s + 1) {
        var ink = false;
        if (inked) {
            ink = ink_at(p, s);
            if (!ink && g.ink.a > 1.5 && px < 0.5) {
                ink = ink_at(p + vec2<i32>(-1, 0), s) || ink_at(p + vec2<i32>(0, -1), s);
            }
        }
        if (ink) {
            // a soft line is the face's own colour gone darker and a little cooler, which
            // keeps edges crisp without a black cartoon outline. The line stays one pixel wide
            // and fades as a pixel covers more world, so far buildings do not turn into ink.
            let face = textureLoad(colour_tex, p, s).rgb;
            let flat_ink = mix(srgb_to_linear(g.ink.rgb), face, 0.14);
            let own = face * vec3<f32>(0.26, 0.29, 0.36);
            let strength = 1.0 - 0.85 * smoothstep(0.28, 1.25, px);
            acc = acc + mix(face, mix(flat_ink, own, g.lightning.w), strength);
        } else {
            acc = acc + textureLoad(colour_tex, p, s).rgb * ao;
        }
    }
    var col = acc / f32(SAMPLE_COUNT);
    if (g.look.z < 0.5 && g.seasons.z > 0.0 && (g.resolve.w > 0.5 || g.local_lights.w > 0.5)) {
        // occluded light is lost from the warm end first, so creases lean cool
        let open_sky = mix(1.0, near_geometry_light(p, centre), g.seasons.z);
        col *= mix(vec3<f32>(0.90, 0.96, 1.06) * open_sky, vec3<f32>(1.0), open_sky * open_sky);
    }
    if (g.look.z < 0.5 && g.resolve.w > 0.5) {
        let open = wide_occlusion(p, centre);
        // Snow already has world-space drift texture and receives the scene's sun shadows.
        let shade = mix(open, 1.0, g.wx.x * 0.34);
        col *= shade * mix(vec3<f32>(0.92, 0.96, 1.06), vec3<f32>(1.0), shade);
        if (g.local_lights.z > 0.01 && u32(centre.y) == 0u) {
            col += window_spill(p, centre) * g.local_lights.z;
        }
        col = screen_reflection(col, p, centre.x);
    }
    if (g.look.z < 0.5 && centre.x > 100000.0) {
        col = sky_dome(p);
    }
    if (g.look.z < 0.5 && (g.resolve.w > 0.5 || g.weather_flow.z > 0.02)) {
        col = aerial_perspective(col, p, centre.x);
    }
    if (g.look.z < 0.5 && centre.x > 1500.0 && centre.x < 100000.0) {
        let xy = world_at(p, centre.x).xy;
        let map_edge = vec2<f32>(1.0 / g.terrain.z);
        let outside = length(max(max(-xy, xy - map_edge), vec2<f32>(0.0)));
        // Only scenery past the playable area dissolves into the sky. The existing
        // atmospheric perspective still shades the city at a distance.
        let fringe = 0.34 * smoothstep(350.0, 2400.0, outside)
            * smoothstep(1500.0, 5100.0, centre.x);
        let horizon = smoothstep(1500.0, 6800.0, outside)
            * smoothstep(5000.0, 16000.0, centre.x);
        let haze = mix(fringe, 1.0, horizon);
        if (haze > 0.0) {
            col = mix(col, sky_dome(p), haze);
        }
    }
    if (g.look.z < 0.5 && g.resolve.w > 0.5 && g.hdr_clouds.w > 0.5) {
        col = sun_shafts(col, p, centre.x);
    }
    if (g.look.z < 0.5 && g.weather_flow.w > 0.5) {
        col = tilt_focus(col, p);
    }
    var volume_opacity = 0.0;
    if (g.look.z < 0.5 && (g.fog.w > 0.005 || (g.shade.w > 0.08 && g.hdr_clouds.x > 0.5))) {
        let volume = atmosphere_at(vec2<f32>(p) + 0.5, centre.x);
        volume_opacity = max(volume.r, volume.b);
        let sun_height = smoothstep(0.03, 0.52, g.sun.z);
        let sun_glow = mix(vec3<f32>(1.95, 0.80, 0.36), vec3<f32>(1.28, 1.25, 1.22), sun_height);
        col = mix(col, srgb_to_linear(g.fog.rgb) * 0.95, volume.r);
        let daylight = smoothstep(0.02, 0.35, g.sun.z);
        let ambient = mix(vec3<f32>(0.035, 0.06, 0.12), vec3<f32>(0.22, 0.29, 0.42), daylight)
            * (1.0 - 0.24 * g.weather_flow.z);
        col = mix(col, ambient, volume.b) + sun_glow * volume.g * 0.72;
    }
    if (g.lightning.z > 0.035 && g.look.z < 0.5) {
        col += vec3<f32>(1.15, 1.55, 2.45) * lightning_bolt(p, centre.x) * 3.0;
    }
    return vec4<f32>(temporal_colour(col, p, centre.x, volume_opacity), min(65000.0, centre.x));
}

// ---- Multi-mip dual-Kawase HDR bloom ----

fn bloom_threshold(c: vec3<f32>) -> vec3<f32> {
    let clamped = min(c, vec3<f32>(12.0));
    let br = max(clamped.r, max(clamped.g, clamped.b));
    let knee = 0.25;
    let threshold = 1.45;
    let soft = clamp(br - threshold + knee, 0.0, 2.0 * knee);
    let soft_term = (soft * soft) / (4.0 * knee + 0.0001);
    let contrib = max(soft_term, br - threshold) / max(br, 0.0001);
    return clamped * max(0.0, contrib);
}

@fragment
fn fs_bloom_prefilter(e: EOut) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(max(textureDimensions(current_frame), vec2<u32>(1u)));
    let half_px = 0.5 / dims;
    let src_uv = e.clip.xy * 2.0 / dims;
    let a = textureSampleLevel(current_frame, bloom_sampler, src_uv + vec2<f32>(-half_px.x, -half_px.y), 0.0).rgb;
    let b = textureSampleLevel(current_frame, bloom_sampler, src_uv + vec2<f32>(half_px.x, -half_px.y), 0.0).rgb;
    let c = textureSampleLevel(current_frame, bloom_sampler, src_uv + vec2<f32>(-half_px.x, half_px.y), 0.0).rgb;
    let d = textureSampleLevel(current_frame, bloom_sampler, src_uv + vec2<f32>(half_px.x, half_px.y), 0.0).rgb;
    return vec4<f32>(bloom_threshold((a + b + c + d) * 0.25), 1.0);
}

@fragment
fn fs_bloom_down(e: EOut) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(max(textureDimensions(current_frame), vec2<u32>(1u)));
    let uv = e.clip.xy * 2.0 / dims;
    let o = 1.0 / dims;
    var s = textureSampleLevel(current_frame, bloom_sampler, uv, 0.0).rgb * 4.0;
    s += textureSampleLevel(current_frame, bloom_sampler, uv + vec2<f32>(-o.x, -o.y), 0.0).rgb;
    s += textureSampleLevel(current_frame, bloom_sampler, uv + vec2<f32>(o.x, -o.y), 0.0).rgb;
    s += textureSampleLevel(current_frame, bloom_sampler, uv + vec2<f32>(-o.x, o.y), 0.0).rgb;
    s += textureSampleLevel(current_frame, bloom_sampler, uv + vec2<f32>(o.x, o.y), 0.0).rgb;
    return vec4<f32>(s * 0.125, 1.0);
}

@fragment
fn fs_bloom_up(e: EOut) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(max(textureDimensions(current_frame), vec2<u32>(1u)));
    let uv = e.clip.xy * 0.5 / dims;
    let o = 1.0 / dims;
    var s = vec3<f32>(0.0);
    s += textureSampleLevel(current_frame, bloom_sampler, uv + vec2<f32>(-o.x * 2.0, 0.0), 0.0).rgb;
    s += textureSampleLevel(current_frame, bloom_sampler, uv + vec2<f32>(o.x * 2.0, 0.0), 0.0).rgb;
    s += textureSampleLevel(current_frame, bloom_sampler, uv + vec2<f32>(0.0, -o.y * 2.0), 0.0).rgb;
    s += textureSampleLevel(current_frame, bloom_sampler, uv + vec2<f32>(0.0, o.y * 2.0), 0.0).rgb;
    s += textureSampleLevel(current_frame, bloom_sampler, uv + vec2<f32>(-o.x, -o.y), 0.0).rgb * 2.0;
    s += textureSampleLevel(current_frame, bloom_sampler, uv + vec2<f32>(o.x, -o.y), 0.0).rgb * 2.0;
    s += textureSampleLevel(current_frame, bloom_sampler, uv + vec2<f32>(-o.x, o.y), 0.0).rgb * 2.0;
    s += textureSampleLevel(current_frame, bloom_sampler, uv + vec2<f32>(o.x, o.y), 0.0).rgb * 2.0;
    return vec4<f32>(s / 12.0, 1.0);
}

@fragment
fn fs_present(e: EOut) -> @location(0) vec4<f32> {
    let bounds = vec2<i32>(g.screen.xy) - vec2<i32>(1);
    let uv = e.clip.xy * g.resolve.xy / g.screen.xy;
    let p = min(vec2<i32>(e.clip.xy * g.resolve.xy), bounds);
    var col = textureLoad(current_frame, p, 0).rgb;
    if (any(g.resolve.xy < vec2<f32>(1.0))) {
        col = textureSampleLevel(current_frame, bloom_sampler, uv, 0.0).rgb;
    }
    if (g.look.z > 0.5) {
        return vec4<f32>(col, 1.0);
    }
    if (g.hdr_clouds.y > 0.001) {
        let bloom = textureSampleLevel(bloom_tex, bloom_sampler, uv, 0.0).rgb;
        col += bloom * g.hdr_clouds.y * 0.42;
    }
    col *= g.temporal.z;
    if (g.hdr_clouds.z >= 0.5) {
        return vec4<f32>(agx_hdr_edr(col), 1.0);
    }
    if (g.temporal.w > 0.5) {
        col = linear_to_srgb(agx_tonemap(col));
    } else {
        col = linear_to_srgb(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)));
    }
    return vec4<f32>(col, 1.0);
}
