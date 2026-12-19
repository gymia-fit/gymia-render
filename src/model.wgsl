// GPU backend for the `model` node: the same passes and shading as the CPU path in
// model.rs (keep the two in step). Passes: sun shadow maps, G-buffer, resolve
// (shading and the box downsample in one).

const PI: f32 = 3.14159265;

// ------------------------------------------------------------------ shared data

struct Sun {
    l: vec4<f32>, // direction toward the sun, w = tan(angle / 2)
    e: vec4<f32>, // energy, w = shadow layer (-1 = none)
    u: vec4<f32>, // shadow basis u, w = u0
    v: vec4<f32>, // shadow basis v, w = v0
    d: vec4<f32>, // texel, max_d, min_d, map resolution
};

struct Globals {
    cam: vec4<f32>,    // f, aspect, width, height (supersampled)
    cam2: vec4<f32>,   // ss, exposure, view (0 agx, 1 filmic, 2 standard), unit
    center: vec4<f32>, // model centre, w = world strength
    envp: vec4<f32>,   // world rotation sin, cos, ao radius, ao strength
    floor: vec4<f32>,  // enabled, y, opacity, size
    rim: vec4<f32>,    // colour, strength (0 = off)
    counts: vec4<u32>, // suns, points, sky occlusion on
    sh: array<vec4<f32>, 9>,
    kernel: array<vec4<f32>, 12>,
    disk: array<vec4<f32>, 16>,
    suns: array<Sun, 8>,
    points: array<vec4<f32>, 16>, // position, energy pairs
    sky: Sun,
};

struct Material {
    base: vec4<f32>, // rgb, metallic
    re: vec4<f32>,   // roughness, emissive rgb
};

// ------------------------------------------------------------------ shadow pass

struct ShadowU {
    u: vec4<f32>, // basis u, w = u0
    v: vec4<f32>, // basis v, w = v0
    l: vec4<f32>, // light dir, w = min_d
    r: vec4<f32>, // extent, max_d
};
@group(0) @binding(20) var<uniform> SU: ShadowU;

@vertex
fn vs_shadow(@location(0) pos: vec3<f32>) -> @builtin(position) vec4<f32> {
    let x = (dot(pos, SU.u.xyz) - SU.u.w) / SU.r.x;
    let y = (dot(pos, SU.v.xyz) - SU.v.w) / SU.r.x;
    let d = dot(pos, SU.l.xyz);
    let z = (SU.r.y - d) / max(SU.r.y - SU.l.w, 1e-6);
    // Row 0 of the map is v = v0 (NDC y = +1).
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, clamp(z, 0.0, 1.0), 1.0);
}

// ------------------------------------------------------------------ G-buffer pass

struct Cam { p: vec4<f32> }; // f, aspect, near
@group(0) @binding(21) var<uniform> CAM: Cam;

struct GOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) nrm: vec3<f32>,
    @location(1) vz: f32,
    @location(2) @interpolate(flat) mat: u32,
};

@vertex
fn vs_gbuf(@location(0) pos: vec3<f32>, @location(1) nrm: vec3<f32>, @location(2) mat: u32) -> GOut {
    var o: GOut;
    // Reversed infinite depth: z_ndc = near / depth (larger = closer).
    o.clip = vec4<f32>(CAM.p.x * pos.x / CAM.p.y, CAM.p.x * pos.y, CAM.p.z, -pos.z);
    o.nrm = nrm;
    o.vz = -pos.z;
    o.mat = mat;
    return o;
}

struct GTargets {
    @location(0) nrm: vec4<f32>,
    @location(1) vz: vec4<f32>,
};

@fragment
fn fs_gbuf(i: GOut) -> GTargets {
    var o: GTargets;
    o.nrm = vec4<f32>(normalize(i.nrm), f32(i.mat));
    o.vz = vec4<f32>(i.vz, 0.0, 0.0, 0.0);
    return o;
}

// ------------------------------------------------------------------ lighting pass

@group(0) @binding(0) var<uniform> G: Globals;
@group(0) @binding(1) var<storage, read> MATS: array<Material>;
@group(0) @binding(2) var g_nrm: texture_2d<f32>;
@group(0) @binding(3) var g_vz: texture_2d<f32>;
@group(0) @binding(4) var shadow_maps: texture_depth_2d_array;
@group(0) @binding(5) var sky_map: texture_depth_2d;
@group(0) @binding(6) var env0: texture_2d<f32>;
@group(0) @binding(7) var env1: texture_2d<f32>;
@group(0) @binding(8) var env2: texture_2d<f32>;
@group(0) @binding(9) var env3: texture_2d<f32>;
@group(0) @binding(10) var env4: texture_2d<f32>;
@group(0) @binding(11) var env5: texture_2d<f32>;
@group(0) @binding(12) var env6: texture_2d<f32>;
@group(0) @binding(13) var env_samp: sampler;

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

fn ign(x: f32, y: f32) -> f32 {
    return fract(52.982918 * fract(0.06711056 * x + 0.00583715 * y));
}

fn smooth01(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn basis_t(n: vec3<f32>) -> vec3<f32> {
    var hint = vec3<f32>(0.0, 1.0, 0.0);
    if (abs(n.y) >= 0.95) { hint = vec3<f32>(1.0, 0.0, 0.0); }
    return normalize(cross(hint, n));
}

// ---- world

var<private> LEVEL_ROUGH: array<f32, 7> = array<f32, 7>(0.0, 0.1, 0.2, 0.35, 0.5, 0.7, 1.0);

fn env_dir(d: vec3<f32>) -> vec3<f32> {
    let s = G.envp.x;
    let c = G.envp.y;
    return vec3<f32>(d.x * c - d.z * s, d.y, d.x * s + d.z * c);
}

fn env_uv(d: vec3<f32>) -> vec2<f32> {
    let b = vec3<f32>(d.x, -d.z, d.y); // view -> Blender world
    let u = -atan2(b.y, b.x) / (2.0 * PI) + 0.5;
    let v = atan2(b.z, length(b.xy)) / PI + 0.5;
    return vec2<f32>(u, 1.0 - v);
}

fn env_level(i: i32, uv: vec2<f32>) -> vec3<f32> {
    switch i {
        case 0: { return textureSampleLevel(env0, env_samp, uv, 0.0).rgb; }
        case 1: { return textureSampleLevel(env1, env_samp, uv, 0.0).rgb; }
        case 2: { return textureSampleLevel(env2, env_samp, uv, 0.0).rgb; }
        case 3: { return textureSampleLevel(env3, env_samp, uv, 0.0).rgb; }
        case 4: { return textureSampleLevel(env4, env_samp, uv, 0.0).rgb; }
        case 5: { return textureSampleLevel(env5, env_samp, uv, 0.0).rgb; }
        default: { return textureSampleLevel(env6, env_samp, uv, 0.0).rgb; }
    }
}

fn env_specular(d: vec3<f32>, rough_in: f32) -> vec3<f32> {
    let rough = clamp(rough_in, 0.0, 1.0);
    let uv = env_uv(d);
    var i = 6;
    for (var k = 0; k < 7; k++) {
        if (LEVEL_ROUGH[k] >= rough) { i = k; break; }
    }
    if (i == 0) { return env_level(0, uv); }
    let r0 = LEVEL_ROUGH[i - 1];
    let r1 = LEVEL_ROUGH[i];
    let t = clamp((rough - r0) / (r1 - r0), 0.0, 1.0);
    return mix(env_level(i - 1, uv), env_level(i, uv), t);
}

fn env_irradiance(n: vec3<f32>) -> vec3<f32> {
    let a1 = 2.0 * PI / 3.0;
    let a2 = PI / 4.0;
    var e = PI * G.sh[0].xyz * 0.282095;
    e += a1 * (G.sh[1].xyz * (0.488603 * n.y) + G.sh[2].xyz * (0.488603 * n.z) + G.sh[3].xyz * (0.488603 * n.x));
    e += a2 * (G.sh[4].xyz * (1.092548 * n.x * n.y) + G.sh[5].xyz * (1.092548 * n.y * n.z)
        + G.sh[6].xyz * (0.315392 * (3.0 * n.z * n.z - 1.0)) + G.sh[7].xyz * (1.092548 * n.x * n.z)
        + G.sh[8].xyz * (0.546274 * (n.x * n.x - n.y * n.y)));
    return max(e, vec3<f32>(0.0));
}

// ---- shadows (PCSS), same as ShadowMap::visibility

fn shadow_depth(layer: i32, s: Sun, x: f32, y: f32) -> f32 {
    let res = s.d.w;
    if (x < 0.0 || y < 0.0 || x >= res || y >= res) { return -1e30; }
    var z: f32;
    if (layer < 0) {
        z = textureLoad(sky_map, vec2<i32>(i32(x), i32(y)), 0);
    } else {
        z = textureLoad(shadow_maps, vec2<i32>(i32(x), i32(y)), layer, 0);
    }
    if (z >= 1.0) { return -1e30; }
    return s.d.y - z * (s.d.y - s.d.z);
}

fn visibility(s: Sun, layer: i32, p0: vec3<f32>, n: vec3<f32>, noise: f32) -> f32 {
    let texel = s.d.x;
    let p = p0 + n * (texel * 1.5);
    let x = (dot(p, s.u.xyz) - s.u.w) / texel;
    let y = (dot(p, s.v.xyz) - s.v.w) / texel;
    let d = dot(p, s.l.xyz);
    let bias = texel * 1.5;
    if (d >= s.d.y) { return 1.0; }
    let sn = sin(noise * 2.0 * PI);
    let cs = cos(noise * 2.0 * PI);
    let search = clamp((s.d.y - d) * s.l.w / texel, 1.5, 48.0);
    var sum = 0.0;
    var nb = 0.0;
    for (var i = 0; i < 16; i++) {
        let o = G.disk[i].xy;
        let sd = shadow_depth(layer, s, x + (o.x * cs - o.y * sn) * search, y + (o.x * sn + o.y * cs) * search);
        if (sd > d + bias) { sum += sd; nb += 1.0; }
    }
    if (nb == 0.0) { return 1.0; }
    let radius = clamp((sum / nb - d) * s.l.w / texel, 1.0, 48.0);
    var lit = 0.0;
    for (var i = 0; i < 16; i++) {
        let o = G.disk[i].xy;
        let sd = shadow_depth(layer, s, x + (o.x * cs - o.y * sn) * radius, y + (o.x * sn + o.y * cs) * radius);
        if (sd <= d + bias) { lit += 1.0; }
    }
    return lit / 16.0;
}

// ---- ambient occlusion, same as Ssao::visibility

fn ssao(p: vec3<f32>, n: vec3<f32>, noise: f32) -> f32 {
    let radius = G.envp.z;
    let strength = G.envp.w;
    if (strength <= 0.0 || radius <= 0.0) { return 1.0; }
    let t0 = basis_t(n);
    let b0 = cross(n, t0);
    let sn = sin(noise * 2.0 * PI);
    let cs = cos(noise * 2.0 * PI);
    let t = t0 * cs + b0 * sn;
    let b = cross(n, t);
    let wf = G.cam.z;
    let hf = G.cam.w;
    let pz = -p.z;
    var occ = 0.0;
    for (var i = 0; i < 12; i++) {
        let k = G.kernel[i].xyz;
        let sp = p + (t * k.x + b * k.y + n * k.z) * radius;
        let sz = -sp.z;
        if (sz <= 1e-4) { continue; }
        let x = (G.cam.x * sp.x / sz / G.cam.y * 0.5 + 0.5) * wf;
        let y = (0.5 - G.cam.x * sp.y / sz * 0.5) * hf;
        if (x < 0.0 || y < 0.0 || x >= wf || y >= hf) { continue; }
        let scene_z = textureLoad(g_vz, vec2<i32>(i32(x), i32(y)), 0).x;
        if (scene_z <= 0.0) { continue; }
        if (scene_z < sz - radius * 0.03) {
            occ += smooth01(0.0, 1.0, radius / max(abs(pz - scene_z), 1e-6));
        }
    }
    let vis = 1.0 - occ / 12.0;
    return pow(max(vis, 0.0), strength);
}

// ---- BSDF

fn ggx_d(nh: f32, a: f32) -> f32 {
    let a2 = a * a;
    let d = nh * nh * (a2 - 1.0) + 1.0;
    return a2 / (PI * d * d);
}

fn smith_v(nv: f32, nl: f32, a: f32) -> f32 {
    let a2 = a * a;
    let gv = nl * sqrt(nv * nv * (1.0 - a2) + a2);
    let gl = nv * sqrt(nl * nl * (1.0 - a2) + a2);
    return 0.5 / max(gv + gl, 1e-6);
}

fn env_brdf(rough: f32, nv: f32) -> vec2<f32> {
    let r = rough * vec4<f32>(-1.0, -0.0275, -0.572, 0.022) + vec4<f32>(1.0, 0.0425, 1.04, -0.04);
    let a004 = min(r.x * r.x, exp2(-9.28 * nv)) * r.x + r.y;
    return vec2<f32>(a004 * -1.04 + r.z, a004 * 1.04 + r.w);
}

/// Shadow visibility of every sun at `p` (1 = lit), same as Lighting::sun_vis.
fn sun_vis(p: vec3<f32>, n: vec3<f32>, noise: f32) -> array<f32, 8> {
    var out = array<f32, 8>(1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0);
    let n_suns = i32(G.counts.x);
    for (var i = 0; i < n_suns; i++) {
        let s = G.suns[i];
        let layer = i32(s.e.w);
        if (layer >= 0) { out[i] = visibility(s, layer, p, n, noise); }
    }
    return out;
}

fn shade(p: vec3<f32>, n_in: vec3<f32>, m: Material, ao: f32, vis_in: array<f32, 8>) -> vec3<f32> {
    var sun_v = vis_in;
    let v = normalize(-p);
    var n = n_in;
    if (dot(n, v) < 0.0) { n = -n; }
    let nv = clamp(dot(n, v), 1e-4, 1.0);
    let base = m.base.rgb;
    let metallic = m.base.w;
    let rough = clamp(m.re.x, 0.02, 1.0);
    let a = rough * rough;
    let f0 = mix(vec3<f32>(0.04), base, metallic);
    let ab = env_brdf(rough, nv);
    let spec_albedo = f0 * ab.x + vec3<f32>(ab.y);
    let energy = vec3<f32>(1.0) + f0 * (1.0 / max(ab.x + ab.y, 1e-3) - 1.0);
    let kd = (vec3<f32>(1.0) - spec_albedo) * (1.0 - metallic);
    let diffuse_albedo = base * kd;

    let irr = env_irradiance(env_dir(n)) * (G.center.w / PI);
    let r = n * (2.0 * dot(n, v)) - v;
    let refl = env_specular(env_dir(r), rough) * G.center.w;
    let spec_occ = clamp(pow(nv + ao, exp2(-16.0 * a - 1.0)) - 1.0 + ao, 0.0, 1.0);
    var c = diffuse_albedo * irr * ao + refl * spec_albedo * energy * spec_occ;

    let n_suns = i32(G.counts.x);
    for (var i = 0; i < n_suns; i++) {
        let s = G.suns[i];
        let vis = sun_v[i];
        let l = s.l.xyz;
        let nl = dot(n, l);
        if (nl <= 0.0 || vis <= 0.0) { continue; }
        let a_light = min(a + s.l.w * 0.5, 1.0);
        let h = normalize(l + v);
        let nh = max(dot(n, h), 0.0);
        let vh = max(dot(v, h), 0.0);
        let fres = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - vh, 5.0);
        let norm = pow(a / a_light, 2.0);
        let spec = fres * (ggx_d(nh, a_light) * norm * smith_v(nv, nl, a)) * energy;
        c += (diffuse_albedo / PI + spec) * s.e.rgb * (nl * vis);
    }
    let n_points = i32(G.counts.y);
    let unit = G.cam2.w;
    for (var i = 0; i < n_points; i++) {
        let lp = G.points[i * 2].xyz;
        let le = G.points[i * 2 + 1].rgb;
        let dv = lp - p;
        let d2 = dot(dv, dv) / (unit * unit);
        let l = normalize(dv);
        let nl = dot(n, l);
        if (nl <= 0.0) { continue; }
        let h = normalize(l + v);
        let nh = max(dot(n, h), 0.0);
        let vh = max(dot(v, h), 0.0);
        let fres = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - vh, 5.0);
        let spec = fres * (ggx_d(nh, a) * smith_v(nv, nl, a)) * energy;
        c += (diffuse_albedo / PI + spec) * le / max(d2, 0.01) * nl;
    }
    if (G.rim.w > 0.0) {
        c += G.rim.rgb * (G.rim.w * pow(1.0 - nv, 5.0));
    }
    return c + m.re.yzw;
}

fn catcher_shadow(p: vec3<f32>, n: vec3<f32>, noise: f32) -> f32 {
    var occ = 0.0;
    var total = 0.0;
    if (G.counts.z != 0u) {
        let e = env_irradiance(env_dir(n));
        let w = (e.x + e.y + e.z) * G.center.w / PI;
        occ += w * (1.0 - visibility(G.sky, -1, p, n, noise));
        total += w;
    }
    let n_suns = i32(G.counts.x);
    for (var i = 0; i < n_suns; i++) {
        let s = G.suns[i];
        let layer = i32(s.e.w);
        if (layer < 0) { continue; }
        let w = (s.e.x + s.e.y + s.e.z) * max(dot(n, s.l.xyz), 0.0);
        occ += w * (1.0 - visibility(s, layer, p, n, noise));
        total += w;
    }
    if (total > 0.0) { return occ / total; }
    return 0.0;
}

// ---- view transforms

fn srgb(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if (x <= 0.0031308) { return x * 12.92; }
    return 1.055 * pow(x, 1.0 / 2.4) - 0.055;
}

fn agx_curve(v: f32) -> f32 {
    let x = (clamp(log2(max(v, 1e-10)), -12.47393, 4.026069) + 12.47393) / (4.026069 + 12.47393);
    let x2 = x * x;
    let x4 = x2 * x2;
    return 15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x - 0.00232;
}

fn agx(c: vec3<f32>) -> vec3<f32> {
    let r = agx_curve(0.84247906 * c.x + 0.0784336 * c.y + 0.079223745 * c.z);
    let g = agx_curve(0.042328242 * c.x + 0.8784686 * c.y + 0.07916613 * c.z);
    let b = agx_curve(0.042375655 * c.x + 0.0784336 * c.y + 0.87914297 * c.z);
    return clamp(vec3<f32>(
        1.196879 * r - 0.09802088 * g - 0.09902974 * b,
        -0.05289685 * r + 1.1519031 * g - 0.09896118 * b,
        -0.052971635 * r - 0.09804345 * g + 1.1510737 * b), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn display(c: vec3<f32>) -> vec3<f32> {
    let view = G.cam2.z;
    if (view < 0.5) { return agx(c); }
    if (view < 1.5) {
        let x = c * 0.6;
        let t = (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
        return vec3<f32>(srgb(t.x), srgb(t.y), srgb(t.z));
    }
    return vec3<f32>(srgb(c.x), srgb(c.y), srgb(c.z));
}

// ------------------------------------------------------------------ resolve pass

// One fragment per output pixel: shade its ss x ss G-buffer samples and average.
// Shadows, AO and the floor are low-frequency, so (as on the CPU) they are
// evaluated once per output pixel, at its first sample of each kind, and reused.
@fragment
fn fs_resolve(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let ss = i32(G.cam2.x + 0.5);
    let o = vec2<i32>(frag.xy) * ss;
    let f = G.cam.x;
    let aspect = G.cam.y;
    var acc = vec4<f32>(0.0);
    var have_cache = false;
    var c_ao = 1.0;
    var c_vis = array<f32, 8>(1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0);
    var have_floor = false;
    var floor_a = 0.0;
    for (var sy = 0; sy < ss; sy++) {
        for (var sx = 0; sx < ss; sx++) {
            let px = o + vec2<i32>(sx, sy);
            let gx = f32(px.x);
            let gy = f32(px.y);
            let noise = ign(gx, gy);
            let ndc_x = (gx + 0.5) / G.cam.z * 2.0 - 1.0;
            let ndc_y = 1.0 - (gy + 0.5) / G.cam.w * 2.0;
            let ray = vec3<f32>(ndc_x * aspect / f, ndc_y / f, -1.0);
            let vz = textureLoad(g_vz, px, 0).x;
            let has_model = vz > 0.0;
            var model_z = 3.4e38;
            if (has_model) { model_z = vz; }

            var on_floor = false;
            if (G.floor.x > 0.5 && ray.y < 0.0 && G.floor.y < 0.0) {
                let t = G.floor.y / ray.y;
                if (t < model_z) {
                    on_floor = true;
                    if (!have_floor) {
                        have_floor = true;
                        let p = ray * t;
                        let unit = G.cam2.w;
                        let rf = length(vec2<f32>(p.x - G.center.x, p.z - G.center.z)) / unit;
                        let fade = 1.0 - smooth01(G.floor.w * 0.5, G.floor.w, rf);
                        if (fade > 0.0) {
                            let up = vec3<f32>(0.0, 1.0, 0.0);
                            let shadow = catcher_shadow(p, up, noise);
                            var ao = 1.0;
                            if (rf < 2.5) { ao = ssao(p, up, noise); }
                            let dark = 1.0 - (1.0 - shadow) * ao;
                            floor_a = clamp(G.floor.z * fade * dark, 0.0, 1.0);
                        }
                    }
                    acc.w += floor_a;
                }
            }
            if (!on_floor && has_model) {
                let p = ray * model_z;
                let g = textureLoad(g_nrm, px, 0);
                let n = normalize(g.xyz);
                if (!have_cache) {
                    have_cache = true;
                    c_ao = ssao(p, n, noise);
                    c_vis = sun_vis(p, n, noise);
                }
                let c = shade(p, n, MATS[u32(g.w + 0.5)], c_ao, c_vis);
                acc += vec4<f32>(display(c * G.cam2.y), 1.0);
            }
        }
    }
    return min(acc / f32(ss * ss), vec4<f32>(1.0));
}
