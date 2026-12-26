//! Tileable 3D Perlin-Worley and multi-octave Worley noise for volumetric clouds.
//!
//! Layout (`Rgba8Unorm`, `SIZE^3`):
//! - R: Perlin-Worley base billow density (smooth FBM sculpted by inverted Worley)
//! - G: Low-frequency Worley billow detail (6 cells)
//! - B: Mid-frequency Worley erosion folds (10 cells)
//! - A: High-frequency wispy erosion (14 cells)

use glam::{IVec3, Vec3};

pub(crate) const SIZE: u32 = 64;

fn hash_u32(mut h: u32) -> u32 {
    h ^= h >> 16;
    h = h.wrapping_mul(0x7feb_352d);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846c_a68b);
    h ^ (h >> 16)
}

fn hash_cell(cell: IVec3, salt: u32) -> u32 {
    hash_u32(
        (cell.x as u32).wrapping_mul(73_856_093)
            ^ (cell.y as u32).wrapping_mul(19_349_663)
            ^ (cell.z as u32).wrapping_mul(83_492_791)
            ^ salt,
    )
}

fn hash01(cell: IVec3, salt: u32) -> f32 {
    (hash_cell(cell, salt) & 0xffff) as f32 / 65_535.0
}

fn remap(value: f32, old_lo: f32, old_hi: f32, new_lo: f32, new_hi: f32) -> f32 {
    let denom = (old_hi - old_lo).max(1e-5);
    new_lo + ((value - old_lo) / denom).clamp(0.0, 1.0) * (new_hi - new_lo)
}

fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// Deterministic unit gradient vector for tileable 3D Perlin noise.
fn gradient(cell: IVec3, period: i32, salt: u32) -> Vec3 {
    let wrapped = cell.rem_euclid(IVec3::splat(period));
    let h = hash_cell(wrapped, salt);
    // Pick from 12 cube-edge directions (classic Perlin table, fast and isotropic).
    match h % 12 {
        0 => Vec3::new(1.0, 1.0, 0.0),
        1 => Vec3::new(-1.0, 1.0, 0.0),
        2 => Vec3::new(1.0, -1.0, 0.0),
        3 => Vec3::new(-1.0, -1.0, 0.0),
        4 => Vec3::new(1.0, 0.0, 1.0),
        5 => Vec3::new(-1.0, 0.0, 1.0),
        6 => Vec3::new(1.0, 0.0, -1.0),
        7 => Vec3::new(-1.0, 0.0, -1.0),
        8 => Vec3::new(0.0, 1.0, 1.0),
        9 => Vec3::new(0.0, -1.0, 1.0),
        10 => Vec3::new(0.0, 1.0, -1.0),
        _ => Vec3::new(0.0, -1.0, -1.0),
    }
}

fn tileable_perlin(p: Vec3, period: i32, salt: u32) -> f32 {
    let scaled = p * period as f32;
    let c = scaled.floor().as_ivec3();
    let f = scaled - c.as_vec3();
    let u = Vec3::new(fade(f.x), fade(f.y), fade(f.z));

    let dot_corner = |dx: i32, dy: i32, dz: i32| {
        let g = gradient(c + IVec3::new(dx, dy, dz), period, salt);
        g.dot(f - Vec3::new(dx as f32, dy as f32, dz as f32))
    };

    let x00 = dot_corner(0, 0, 0) + (dot_corner(1, 0, 0) - dot_corner(0, 0, 0)) * u.x;
    let x10 = dot_corner(0, 1, 0) + (dot_corner(1, 1, 0) - dot_corner(0, 1, 0)) * u.x;
    let x01 = dot_corner(0, 0, 1) + (dot_corner(1, 0, 1) - dot_corner(0, 0, 1)) * u.x;
    let x11 = dot_corner(0, 1, 1) + (dot_corner(1, 1, 1) - dot_corner(0, 1, 1)) * u.x;
    let y0 = x00 + (x10 - x00) * u.y;
    let y1 = x01 + (x11 - x01) * u.y;
    (y0 + (y1 - y0) * u.z) * 0.5 + 0.5
}

fn perlin_fbm(p: Vec3) -> f32 {
    let a = tileable_perlin(p, 4, 17);
    let b = tileable_perlin(p, 8, 53);
    let c = tileable_perlin(p, 16, 131);
    (a * 0.57 + b * 0.29 + c * 0.14).clamp(0.0, 1.0)
}

/// Precomputed tileable Worley lattice for fast O(27) sampling per octave.
struct WorleyGrid {
    cells: i32,
    offsets: Vec<Vec3>,
}

impl WorleyGrid {
    fn new(cells: i32, salt: u32) -> Self {
        let count = (cells * cells * cells) as usize;
        let mut offsets = Vec::with_capacity(count);
        for z in 0..cells {
            for y in 0..cells {
                for x in 0..cells {
                    let p = IVec3::new(x, y, z);
                    offsets.push(
                        Vec3::new(
                            hash01(p, salt),
                            hash01(p, salt.wrapping_add(37)),
                            hash01(p, salt.wrapping_add(97)),
                        ) * 0.78
                            + 0.11,
                    );
                }
            }
        }
        Self { cells, offsets }
    }

    #[inline]
    fn idx(&self, p: IVec3) -> usize {
        let w = p.rem_euclid(IVec3::splat(self.cells));
        (w.x + self.cells * (w.y + self.cells * w.z)) as usize
    }

    /// Inverted Worley distance in [0, 1]: bright round pillows at cell centers.
    fn sample_inverted(&self, uvw: Vec3) -> f32 {
        let p = uvw * self.cells as f32;
        let cell = p.floor().as_ivec3();
        let mut closest_sq = f32::INFINITY;
        for dz in -1..=1 {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let c = cell + IVec3::new(dx, dy, dz);
                    let pt = c.as_vec3() + self.offsets[self.idx(c)];
                    let d2 = p.distance_squared(pt);
                    if d2 < closest_sq {
                        closest_sq = d2;
                    }
                }
            }
        }
        1.0 - (closest_sq.sqrt() * 0.96).clamp(0.0, 1.0)
    }
}

pub(crate) fn bake() -> Vec<u8> {
    let w4 = WorleyGrid::new(4, 7);
    let w6 = WorleyGrid::new(6, 71);
    let w10 = WorleyGrid::new(10, 211);
    let w14 = WorleyGrid::new(14, 521);

    let inv = 1.0 / SIZE as f32;
    let voxel_count = (SIZE * SIZE * SIZE) as usize;
    let mut raw_r = Vec::with_capacity(voxel_count);
    let mut bytes = Vec::with_capacity(4 * voxel_count);

    let mut r_min = f32::INFINITY;
    let mut r_max = f32::NEG_INFINITY;

    for z in 0..SIZE {
        let uz = (z as f32 + 0.5) * inv;
        for y in 0..SIZE {
            let uy = (y as f32 + 0.5) * inv;
            for x in 0..SIZE {
                let ux = (x as f32 + 0.5) * inv;
                let uvw = Vec3::new(ux, uy, uz);

                let perlin = perlin_fbm(uvw);
                let base_worley = w4.sample_inverted(uvw);
                let low_worley = w6.sample_inverted(uvw);
                let mid_worley = w10.sample_inverted(uvw);
                let high_worley = w14.sample_inverted(uvw);

                // Classic Schneider Perlin-Worley: smooth cumulus mass sculpted by cellular billows.
                let worley_fbm_base = base_worley * 0.625 + low_worley * 0.25 + mid_worley * 0.125;
                let perlin_worley = remap(perlin, 1.0 - worley_fbm_base, 1.0, 0.0, 1.0);
                let shape = (perlin_worley * 0.55 + base_worley * 0.45).clamp(0.0, 1.0);
                r_min = r_min.min(shape);
                r_max = r_max.max(shape);
                raw_r.push(shape);

                bytes.extend_from_slice(&[
                    0,
                    (low_worley * 255.0).round() as u8,
                    (mid_worley * 255.0).round() as u8,
                    (high_worley * 255.0).round() as u8,
                ]);
            }
        }
    }
    let span = (r_max - r_min).max(1e-5);
    for (i, shape) in raw_r.into_iter().enumerate() {
        let norm = ((shape - r_min) / span).clamp(0.0, 1.0);
        bytes[i * 4] = (norm * 255.0).round() as u8;
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baked_volume_has_expected_size_variance_and_tileable_edges() {
        let data = bake();
        assert_eq!(data.len(), (SIZE * SIZE * SIZE * 4) as usize);

        // Every channel must span a meaningful dynamic range.
        for ch in 0..4 {
            let mut min = u8::MAX;
            let mut max = u8::MIN;
            for px in data.chunks_exact(4) {
                min = min.min(px[ch]);
                max = max.max(px[ch]);
            }
            assert!(
                max.saturating_sub(min) > 120,
                "channel {ch} range too narrow: {min}..={max}"
            );
        }

        // Opposite faces should vary smoothly (periodicity check on the x-seam).
        let stride_y = (SIZE * 4) as usize;
        let stride_z = (SIZE * SIZE * 4) as usize;
        let mut seam_diff = 0u64;
        let mut count = 0u64;
        for z in 0..SIZE as usize {
            for y in 0..SIZE as usize {
                let a = z * stride_z + y * stride_y;
                let b = a + (SIZE as usize - 1) * 4;
                seam_diff += u64::from(data[a].abs_diff(data[b]));
                count += 1;
            }
        }
        let mean_diff = seam_diff as f64 / count as f64;
        assert!(
            mean_diff < 28.0,
            "x-seam discontinuity too high: {mean_diff:.2}"
        );
    }
}
