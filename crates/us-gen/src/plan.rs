//! Stage two: split the land into additions, lay each out, tie everything together.

use crate::geom::{
    Pt, area, area_signed, axis_angle, bbox, centroid, closed, cos, dedup, dist_pt_line,
    dist_pt_ring, dist_ring_line, length, min_rect, open_ring, point_in_ring, pt, rotate_all, sin,
};
use crate::index::{SegIndex, uncovered_pieces};
use crate::junctions;
use crate::lots;
use crate::patterns::{Layout, Line, curvy_local, grid_lines, pods};
use crate::polygonize::{polygonize, split_polygon};
use crate::relief::{self, Relief};
use crate::rng::Rng;
use crate::rockcoast::{CoastField, MesaField, RockCoast};
use crate::skeleton::{self, highway};
use crate::terrain::Terrain;
use crate::world::{HALL, HWY_Y, Lake, River, S, dist_hall, map_ring, noise};
use crate::{Addition, CulDeSac, Pattern, Preset, Road, RoadClass, Settings, Town, Zone};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tag {
    Skeleton,
    Border,
    Interior,
    Cul,
}

#[derive(Clone, Debug)]
pub struct Draft {
    pub line: Line,
    pub class: RoadClass,
    pub tag: Tag,
    pub addition: usize,
}

pub struct Built {
    pub drafts: Vec<Draft>,
    pub additions: Vec<Addition>,
}

/// Steepness above which a hillside stays wooded and unbuilt.
const WOODED_SLOPE: f64 = 0.09;

fn poly_intersection(a: &[Pt], b: &[Pt]) -> Vec<Vec<Pt>> {
    use geo::BooleanOps;
    let res = to_geo(a).intersection(&to_geo(b));
    res.0.iter().map(ring_from_geo).collect()
}

/// Mean steepness over a patch, from a coarse sample.
fn mean_slope(terrain: &Terrain, p: &[Pt]) -> f64 {
    let (lo, hi) = bbox(p);
    let (mut sum, mut n) = (0.0, 0.0);
    let mut x = lo.x + 30.0;
    while x < hi.x {
        let mut y = lo.y + 30.0;
        while y < hi.y {
            let q = pt(x, y);
            if point_in_ring(q, p) {
                sum += terrain.slope(q);
                n += 1.0;
            }
            y += 60.0;
        }
        x += 60.0;
    }
    if n == 0.0 {
        terrain.slope(centroid(p))
    } else {
        sum / n
    }
}

/// Which way the streets of a patch should run: along the shore near a lake, along the
/// contours on sloping ground, otherwise `None` (the pattern picks its own).
fn flow_angle(terrain: &Terrain, lake: Option<&Lake>, c: Pt) -> Option<f64> {
    if let Some(l) = lake {
        let ring = l.ring(0.0);
        if dist_pt_ring(c, &ring) < 650.0 {
            let a = crate::geom::atan2(c.y - l.c.y, c.x - l.c.x) + std::f64::consts::FRAC_PI_2;
            return Some(a.rem_euclid(std::f64::consts::PI));
        }
    }
    terrain.contour_angle(c, 0.05)
}

/// Cut commercial corner squares off big patches where two big roads meet.
fn carve_corners(
    patches: Vec<Vec<Pt>>,
    roads: &[(Line, RoadClass)],
    rng: &mut Rng,
) -> (Vec<Vec<Pt>>, Vec<bool>) {
    let mut out: Vec<Vec<Pt>> = Vec::new();
    let mut corner: Vec<bool> = Vec::new();
    for p in patches {
        if area(&p) < 120_000.0 {
            out.push(p);
            corner.push(false);
            continue;
        }
        let (ang, l, w) = min_rect(&p);
        let c = centroid(&p);
        let mut rest = vec![p.clone()];
        let mut cuts: Vec<Vec<Pt>> = Vec::new();
        for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let cx = pt(c.x + sx * l / 2.0, c.y + sy * w / 2.0);
            let cr = rotate_all(&[cx], c, ang)[0];
            // only real corners: the patch has a vertex there
            if !p.iter().any(|v| v.dist(cr) < 25.0) {
                continue;
            }
            // commercial corners sit where two arterials cross
            let arterials = roads
                .iter()
                .filter(|(l, c)| *c == RoadClass::Arterial && dist_pt_line(cr, l) < 25.0)
                .count();
            if arterials < 2 || !rng.chance(0.7) {
                continue;
            }
            let side = (210.0 + rng.uniform(-30.0, 40.0)).min(0.6 * w.min(l));
            let sq = [
                pt(0.0, 0.0),
                pt(-sx * side, 0.0),
                pt(-sx * side, -sy * side),
                pt(0.0, -sy * side),
            ]
            .iter()
            .map(|q| rotate_all(&[pt(cx.x + q.x, cx.y + q.y)], c, ang)[0])
            .collect::<Vec<Pt>>();
            cuts.push(sq);
        }
        for sq in &cuts {
            for piece in poly_intersection(&p, sq) {
                if area(&piece) > 3000.0 && min_rect(&piece).2 >= 30.0 {
                    out.push(piece);
                    corner.push(true);
                }
            }
            rest = rest.iter().flat_map(|r| poly_difference(r, sq)).collect();
        }
        for r in rest {
            if area(&r) > 3000.0 && min_rect(&r).2 >= 30.0 {
                out.push(r);
                corner.push(false);
            }
        }
    }
    (out, corner)
}

fn to_geo(ring: &[Pt]) -> geo::Polygon<f64> {
    geo::Polygon::new(
        geo::LineString::from(ring.iter().map(|p| (p.x, p.y)).collect::<Vec<_>>()),
        vec![],
    )
}

fn ring_from_geo(p: &geo::Polygon<f64>) -> Vec<Pt> {
    let mut v: Vec<Pt> = p.exterior().coords().map(|c| pt(c.x, c.y)).collect();
    v = open_ring(&v);
    if area_signed(&v) < 0.0 {
        v.reverse();
    }
    v
}

fn poly_difference(a: &[Pt], b: &[Pt]) -> Vec<Vec<Pt>> {
    use geo::BooleanOps;
    let res = to_geo(a).difference(&to_geo(b));
    res.0.iter().map(ring_from_geo).collect()
}

pub(crate) fn difference_rings(a: &[Pt], b: &[Pt]) -> Vec<Vec<Pt>> {
    poly_difference(a, b)
}

pub(crate) fn intersect_rings(a: &[Pt], b: &[Pt]) -> Vec<Vec<Pt>> {
    poly_intersection(a, b)
}

/// Union of overlapping rings.
pub(crate) fn union_rings(rings: &[Vec<Pt>]) -> Vec<Vec<Pt>> {
    use geo::BooleanOps;
    let Some((first, rest)) = rings.split_first() else {
        return Vec::new();
    };
    let mut acc = geo::MultiPolygon(vec![to_geo(first)]);
    for r in rest {
        acc = acc.union(&to_geo(r));
    }
    acc.0.iter().map(ring_from_geo).collect()
}

fn touches_edge(p: &[Pt]) -> bool {
    p.iter()
        .any(|q| q.x <= 2.0 || q.x >= S - 2.0 || q.y >= S - 2.0)
}

fn make_patches(
    roads: &[(Line, RoadClass)],
    rails: &[Line],
    river: &River,
    zones: &[Vec<Pt>],
    relief: Option<&Relief>,
    rng: &mut Rng,
) -> Vec<Vec<Pt>> {
    let mut lines: Vec<Line> = roads.iter().map(|(l, _)| l.clone()).collect();
    lines.extend(rails.iter().cloned());
    lines.push(closed(&map_ring()));
    let band = river.band(-60.0, 60.0);
    let mut out = Vec::new();
    for sb in polygonize(&lines) {
        let mut dry = match relief {
            Some(r) => r.dry_parts(&sb, &band),
            None => poly_difference(&sb, &band),
        };
        for z in zones {
            dry = dry
                .into_iter()
                .flat_map(|q| {
                    // a face that surrounds the lake has it as a hole the ring cannot carry:
                    // cut it in two through the lake first
                    let c = centroid(z);
                    if point_in_ring(c, &q) {
                        split_polygon(&q, &[vec![pt(c.x, c.y - 6000.0), pt(c.x, c.y + 6000.0)]])
                    } else {
                        vec![q]
                    }
                })
                .collect::<Vec<_>>()
                .iter()
                .flat_map(|q| poly_difference(q, z))
                // float trouble can leave the lake's own face whole: drop anything inside it
                .filter(|q| !point_in_ring(centroid(q), z))
                .collect();
        }
        for p in dry {
            let a = area(&p);
            // slivers (a thin strip between two roads that nearly meet) make no use of land
            if a < 3000.0 || min_rect(&p).2 < 30.0 {
                continue;
            }
            if a < 220000.0 {
                out.push(p);
                continue;
            }
            let (ang, l, w) = min_rect(&p);
            let c = centroid(&p);
            let n = ((l / 420.0) as usize).max(2);
            let mut cuts: Vec<Line> = Vec::new();
            for i in 1..n {
                let f = (i as f64 / n as f64 - 0.5) * l + rng.uniform(-40.0, 40.0);
                cuts.push(rotate_all(
                    &[pt(c.x + f, c.y - 4000.0), pt(c.x + f, c.y + 4000.0)],
                    c,
                    ang,
                ));
            }
            if w > 600.0 {
                cuts.push(rotate_all(
                    &[pt(c.x - 4000.0, c.y), pt(c.x + 4000.0, c.y)],
                    c,
                    ang,
                ));
            }
            let pieces = if cuts.is_empty() {
                vec![p.clone()]
            } else {
                split_polygon(&p, &cuts)
            };
            out.extend(
                pieces
                    .into_iter()
                    .filter(|q| area(q) > 3000.0 && min_rect(q).2 >= 30.0),
            );
        }
    }
    out
}

const CATALOGUE: [(f64, f64, bool); 7] = [
    (100.0, 80.0, true),
    (120.0, 75.0, true),
    (160.0, 70.0, false),
    (200.0, 80.0, false),
    (95.0, 95.0, true),
    (180.0, 65.0, true),
    (240.0, 90.0, false),
];

struct Specials {
    campus: bool,
    cemetery: bool,
    golf: bool,
    mall: bool,
    harbour: u8,
}

/// What the newer styles add to the stage: land that roads and streets keep out of, and water.
#[derive(Default)]
pub struct Extra {
    pub style: Option<Preset>,
    /// Rings that no street or patch may enter (rock, the sea and its cliff edge).
    pub zones: Vec<Vec<Pt>>,
    /// Rings that junction work keeps clear of.
    pub wet: Vec<Vec<Pt>>,
    /// Rings round rock that a road meets and follows (red rock towns).
    pub rings: Vec<Vec<Pt>>,
    pub sea: Option<CoastField>,
}

pub fn generate(preset: Preset, seed: u64, st: &Settings) -> Town {
    // the road and lot layout follows the base style until a newer style has its own
    let style = preset;
    let preset = preset.base();
    let mut river_rng = Rng::new(seed, 0x71e7);
    let river = match style {
        Preset::Gorge => River::gorge(&mut river_rng),
        Preset::Valley => River::valley(&mut river_rng),
        // the sea takes the place of the river
        Preset::Coast => River::none(),
        _ => River::new(&mut river_rng),
    };
    let lake = (style == Preset::LakeTown).then(|| Lake::new(&mut Rng::new(seed, 0x1a4e)));
    let mut terrain = match style {
        Preset::Gorge | Preset::Valley => Terrain::styled(seed, &river, style),
        _ => Terrain::new(seed, &river, lake.as_ref().map(|l| (l.c, l.r))),
    };
    let mut pad = 0.0;
    let relief = relief::build(style, seed, &river, &terrain, &mut pad);
    let mut extra = Extra::default();
    match style {
        Preset::Mesa => {
            // where roads of the plain layout end: rock keeps clear of them so no road is cut
            // short by a rock and left with a dead end
            let probe = skeleton::build(
                preset,
                seed,
                &river,
                st,
                &terrain,
                None,
                &Extra {
                    style: Some(style),
                    ..Extra::default()
                },
            );
            let ends: Vec<Pt> = probe
                .roads
                .iter()
                .filter(|(_, c)| *c != RoadClass::Highway)
                .flat_map(|(l, _)| [l[0], *l.last().unwrap()])
                .filter(|p| p.x > 1.0 && p.x < S - 1.0 && p.y < S - 1.0 && p.y > HWY_Y + 1.0)
                .collect();
            let field = MesaField::new(seed, st.arterial_spacing / 2.0, &river, &ends);
            extra.zones = field.formations.iter().map(|f| f.footprint(10.0)).collect();
            extra.wet = field.formations.iter().map(|f| f.footprint(40.0)).collect();
            extra.rings = field.formations.iter().map(|f| f.footprint(16.0)).collect();
            terrain = terrain.with_rock(RockCoast::Mesa(field));
        }
        Preset::Coast => {
            let field = CoastField::new(seed);
            extra.zones = vec![field.road_zone(72.0)];
            extra.wet = vec![field.road_zone(150.0)];
            extra.sea = Some(field.clone());
            terrain = terrain.with_rock(RockCoast::Coast(field));
        }
        _ => {}
    }
    extra.style = Some(style);
    let built = build(
        preset,
        seed,
        &river,
        st,
        &terrain,
        lake.as_ref(),
        relief.as_ref(),
        &extra,
    );
    // Survey the established route before siting buildings against its finished ground.
    if st.version >= 4
        && let Some(mut field) = extra.sea.clone()
    {
        field.grade_coast_road(|p| terrain.height_at(p));
        terrain = terrain.with_rock(RockCoast::Coast(field));
    }
    let mut drafts = built.drafts;
    let additions = built.additions;

    for d in &mut drafts {
        snap_to_bounds(&mut d.line);
    }
    if st.version >= 5 {
        ease_collector_hooks(&mut drafts);
    }
    // cul-de-sac ends
    let mut culs: Vec<CulDeSac> = Vec::new();
    for d in &drafts {
        if d.tag == Tag::Cul {
            culs.push(CulDeSac {
                pos: *d.line.last().unwrap(),
                addition: d.addition,
            });
        }
    }

    // hall site and lots
    let mut idx = SegIndex::new(S, 64.0);
    for (i, d) in drafts.iter().enumerate() {
        idx.add_line(&d.line, i as u32);
    }
    let hall_radius = 14.0;
    let hall = pick_hall_site(&idx, &drafts, hall_radius, &river);
    let mut lot_rng = Rng::new(seed, 0x107);
    let mut water = if style == Preset::Coast {
        Vec::new()
    } else {
        vec![river.band(-40.0, 40.0)]
    };
    if let Some(l) = &lake {
        water.push(l.ring(0.0));
    }
    if let Some(c) = &extra.sea {
        water.push(c.sea_ring());
    }
    // no lot (not even a farm) stands on rock or its talus
    let mut lot_keepout = water.clone();
    if style == Preset::Mesa {
        lot_keepout.extend(extra.zones.iter().cloned());
    }
    if st.version >= 6
        && matches!(
            style,
            Preset::Grid
                | Preset::Winding
                | Preset::Sunbelt
                | Preset::Crossroads
                | Preset::LakeTown
        )
    {
        terrain = terrain.with_fbm(seed ^ 0xfb60);
    }
    let (lots, stations, centres) = lots::make_lots(
        &drafts,
        &culs,
        &additions,
        hall,
        hall_radius,
        &lot_keepout,
        &terrain,
        &mut lot_rng,
        preset,
        st.version,
    );

    // output roads: big roads first, then streets by class
    drafts.sort_by_key(|d| match d.class {
        RoadClass::Highway => 0,
        RoadClass::Arterial => 1,
        RoadClass::Rail => 2,
        RoadClass::Collector => 3,
        RoadClass::Local => 4,
        RoadClass::Alley => 5,
    });
    let roads = drafts
        .into_iter()
        .map(|d| Road {
            class: d.class,
            points: d.line,
        })
        .collect();
    Town {
        preset: style,
        seed,
        size: S,
        highway_y: HWY_Y,
        roads,
        cul_de_sacs: culs,
        additions,
        lots,
        water,
        hall,
        hall_radius,
        terrain,
        gen_version: st.version,
        stations,
        centres,
    }
}

/// The overlay step leaves coordinates a millionth of a metre off the map bounds: put them back.
fn snap_to_bounds(line: &mut [Pt]) {
    let snap = |v: &mut f64, target: f64| {
        if (*v - target).abs() < 1e-4 {
            *v = target;
        }
    };
    for p in line {
        snap(&mut p.x, 0.0);
        snap(&mut p.x, S);
        snap(&mut p.y, S);
        snap(&mut p.y, HWY_Y);
    }
}

fn pick_hall_site(idx: &SegIndex, drafts: &[Draft], radius: f64, river: &River) -> Pt {
    let nominal = pt(HALL.x + 50.0, HALL.y + 40.0);
    let band = river.band(-40.0 - radius - 8.0, 40.0 + radius + 8.0);
    let ok = |c: Pt| {
        let mut clear = true;
        idx.for_each_within(c, radius + 14.0, |d, o| {
            if d < drafts[o as usize].class.half_width() + radius + 1.0 {
                clear = false;
            }
        });
        clear && !point_in_ring(c, &band)
    };
    if ok(nominal) {
        return nominal;
    }
    let mut r = 4.0;
    while r < 260.0 {
        let n = ((r * 0.5) as usize).max(8);
        for k in 0..n {
            let a = std::f64::consts::TAU * k as f64 / n as f64;
            let c = pt(nominal.x + r * cos(a), nominal.y + r * sin(a));
            if ok(c) {
                return c;
            }
        }
        r += 4.0;
    }
    nominal
}

#[allow(clippy::too_many_arguments)]
pub fn build(
    preset: Preset,
    seed: u64,
    river: &River,
    st: &Settings,
    terrain: &Terrain,
    lake: Option<&Lake>,
    relief: Option<&Relief>,
    extra: &Extra,
) -> Built {
    let mut rng = Rng::new(seed, 0xa11);
    let sk = match relief {
        Some(r) => {
            let mut roads = vec![(highway(), RoadClass::Highway)];
            roads.extend(r.roads.iter().cloned());
            skeleton::Skeleton {
                roads,
                rails: r.rails.clone(),
                rail_angle: r.rail_angle,
            }
        }
        None => skeleton::build(preset, seed, river, st, terrain, lake, extra),
    };
    let main_ang = std::f64::consts::FRAC_PI_2;
    let rail_ang = sk.rail_angle;
    let mut zones: Vec<Vec<Pt>> = lake.map(|l| l.ring(55.0)).into_iter().collect();
    zones.extend(extra.zones.iter().cloned());
    let patches = make_patches(&sk.roads, &sk.rails, river, &zones, relief, &mut rng);
    let (patches, corner) = if preset == Preset::Sunbelt {
        carve_corners(patches, &sk.roads, &mut rng)
    } else {
        let n = patches.len();
        (patches, vec![false; n])
    };

    let mut drafts: Vec<Draft> = Vec::new();
    for (l, c) in &sk.roads {
        drafts.push(Draft {
            line: l.clone(),
            class: *c,
            tag: Tag::Skeleton,
            addition: usize::MAX,
        });
    }
    for r in &sk.rails {
        drafts.push(Draft {
            line: r.clone(),
            class: RoadClass::Rail,
            tag: Tag::Skeleton,
            addition: usize::MAX,
        });
    }
    let big: Vec<Line> = sk
        .roads
        .iter()
        .filter(|(_, c)| {
            matches!(c, RoadClass::Highway | RoadClass::Arterial)
                || (preset == Preset::Sunbelt && *c == RoadClass::Collector)
        })
        .map(|(l, _)| l.clone())
        .collect();
    let hwy = highway();

    let mut order: Vec<usize> = (0..patches.len()).collect();
    let keyed: Vec<(f64, f64, f64)> = patches
        .iter()
        .map(|p| {
            let c = centroid(p);
            (dist_hall(c), c.x, c.y)
        })
        .collect();
    order.sort_by(|&a, &b| {
        keyed[a]
            .0
            .total_cmp(&keyed[b].0)
            .then(keyed[a].1.total_cmp(&keyed[b].1))
            .then(keyed[a].2.total_cmp(&keyed[b].2))
    });

    let mut sp = Specials {
        campus: false,
        cemetery: false,
        golf: false,
        mall: false,
        harbour: 0,
    };
    let mut additions: Vec<Addition> = Vec::new();
    let mut borders_wanted: Vec<usize> = Vec::new();

    for &pi in &order {
        let p = &patches[pi];
        let c = centroid(p);
        let d = dist_hall(c);
        let reff = st.reach * (0.85 + 0.3 * noise(c.x, c.y));
        let near_rail = sk.rails.iter().any(|r| dist_ring_line(p, r) < 5.0);
        let near_hwy = dist_ring_line(p, &hwy) < 5.0;
        let ai = additions.len();
        if (touches_edge(p) && d > 1200.0) || d > reff {
            additions.push(Addition {
                polygon: p.clone(),
                zone: Zone::Farm,
                pattern: Pattern::Farmland,
                distance: d,
                entrances: vec![],
            });
            continue;
        }
        let r = rng.f64();
        let flow = flow_angle(terrain, lake, c);
        let lake_ang =
            lake.and_then(|_| flow.filter(|_| dist_pt_ring(c, &lake.unwrap().ring(0.0)) < 650.0));
        let woods = d > 600.0 && mean_slope(terrain, p) > WOODED_SLOPE;
        // the small district on a gorge's riverside flat is always built on
        let on_flat = relief.is_some() && terrain.gorge().is_some() && terrain.height_at(c) < 8.0;
        let mut lay = Layout::default();
        let mut zone: Zone;
        let mut pattern: Pattern;
        let mut is_pod = false;
        let mut street_class = RoadClass::Local;
        let origin_c = c;
        if woods {
            zone = Zone::Park;
            pattern = Pattern::Park;
        } else if corner[pi] {
            zone = Zone::Mall;
            pattern = Pattern::Mall;
            lay.streets = grid_lines(
                p,
                0.0,
                1e9,
                160.0,
                (0.0, 0.0),
                false,
                HALL,
                0.0,
                (0.0, 0.0),
                &mut rng,
            )
            .0;
        } else if sp.harbour < 3
            && d > 520.0
            && extra
                .sea
                .as_ref()
                .is_some_and(|f| f.harbour_weight(c.x, c.y) > 0.3)
        {
            // the harbour district: warehouses and workshops on the low ground by the beach
            sp.harbour += 1;
            zone = Zone::Industry;
            pattern = Pattern::Industry;
            lay.streets = grid_lines(
                p,
                0.0,
                220.0,
                1e9,
                (0.0, 0.0),
                false,
                HALL,
                0.0,
                (0.0, 0.0),
                &mut rng,
            )
            .0;
        } else if near_hwy && !sp.mall && (c.x - HALL.x).abs() < 900.0 && d > 600.0 {
            zone = Zone::Mall;
            pattern = Pattern::Mall;
            sp.mall = true;
            lay.streets = grid_lines(
                p,
                0.0,
                1e9,
                160.0,
                (0.0, 0.0),
                false,
                HALL,
                0.0,
                (0.0, 0.0),
                &mut rng,
            )
            .0;
        } else if near_hwy && d > 500.0 && (preset != Preset::Sunbelt || r < 0.2) {
            zone = Zone::Industry;
            pattern = Pattern::Industry;
            lay.streets = grid_lines(
                p,
                0.0,
                220.0,
                1e9,
                (0.0, 0.0),
                false,
                HALL,
                0.0,
                (0.0, 0.0),
                &mut rng,
            )
            .0;
        } else if d < 520.0 {
            zone = Zone::Core;
            if matches!(
                preset,
                Preset::Grid | Preset::Crossroads | Preset::Sunbelt | Preset::LakeTown
            ) {
                pattern = Pattern::OldTownGrid;
                let alleys = rng.chance(st.core_alley);
                let ang = lake_ang.unwrap_or(main_ang);
                let (s, l) = grid_lines(
                    p,
                    ang,
                    st.core_depth,
                    st.core_len,
                    (0.0, 0.0),
                    alleys,
                    HALL,
                    0.0,
                    (st.jog_prob, st.jog),
                    &mut rng,
                );
                lay.streets = s;
                lay.lanes = l;
            } else {
                pattern = Pattern::CrookedGrid;
                let a = main_ang + rng.uniform(-14.0, 14.0).to_radians();
                let ph = (rng.uniform(0.0, 85.0), rng.uniform(0.0, 70.0));
                let (s, l) =
                    grid_lines(p, a, 70.0, 85.0, ph, false, HALL, 8.0, (0.0, 0.0), &mut rng);
                lay.streets = s;
                lay.lanes = l;
            }
        } else if near_rail && d < 1400.0 && r < 0.55 {
            zone = if r < 0.3 { Zone::Industry } else { Zone::Inner };
            pattern = if zone == Zone::Industry {
                Pattern::Industry
            } else {
                Pattern::RailGrid
            };
            let ph = (rng.uniform(0.0, 140.0), 0.0);
            let (s, l) = grid_lines(
                p,
                rail_ang,
                90.0,
                140.0,
                ph,
                zone == Zone::Inner && rng.chance(st.cat_alley),
                HALL,
                0.0,
                (st.jog_prob, st.jog),
                &mut rng,
            );
            lay.streets = s;
            lay.lanes = l;
        } else if d < 1100.0 && !sp.cemetery && r < 0.1 && !on_flat {
            zone = Zone::Park;
            pattern = Pattern::Cemetery;
            sp.cemetery = true;
        } else if d > 650.0 && d < 1200.0 && !sp.campus && area(p) > 120000.0 {
            zone = Zone::Campus;
            pattern = Pattern::Campus;
            sp.campus = true;
            street_class = RoadClass::Collector;
            let (s, cs) = curvy_local(p, &mut rng, 150.0, 40.0, Some(260.0), false, 170.0, flow);
            lay.streets = s;
            lay.culs = cs;
        } else if st.pod_from < 1000.0
            && d >= st.pod_from
            && (r < st.pod_share || preset != Preset::Sunbelt)
        {
            zone = Zone::Outer;
            let entries: Vec<&[Pt]> = big
                .iter()
                .filter(|e| dist_ring_line(p, e) < 3.0)
                .map(|e| e.as_slice())
                .collect();
            if let Some(l) = pods(p, &entries, &mut rng).filter(|_| !entries.is_empty()) {
                pattern = Pattern::Pods;
                is_pod = true;
                lay = l;
            } else {
                pattern = Pattern::Loops;
                let (s, cs) = curvy_local(
                    p,
                    &mut rng,
                    120.0 * st.street_spacing,
                    42.0,
                    None,
                    true,
                    150.0,
                    flow,
                );
                lay.streets = s;
                lay.culs = cs;
            }
        } else if d < 1150.0 {
            zone = Zone::Inner;
            if matches!(
                preset,
                Preset::Grid | Preset::Crossroads | Preset::Sunbelt | Preset::LakeTown
            ) {
                pattern = Pattern::CatalogueGrid;
                let (depth, len, al) = CATALOGUE[rng.below(CATALOGUE.len())];
                let (depth, len) = (depth * st.block_scale, len * st.block_scale);
                let ang = if rng.f64() < 0.65 {
                    main_ang
                } else if rng.f64() < 0.5 {
                    rail_ang
                } else {
                    axis_angle(p)
                };
                let ang = if preset == Preset::Grid {
                    ang
                } else {
                    flow.unwrap_or(ang)
                };
                let al = al && rng.chance(st.cat_alley);
                let ph = (rng.uniform(0.0, len), rng.uniform(0.0, depth));
                let (s, l) = grid_lines(
                    p,
                    ang,
                    depth,
                    len,
                    ph,
                    al,
                    origin_c,
                    0.0,
                    (st.jog_prob, st.jog),
                    &mut rng,
                );
                lay.streets = s;
                lay.lanes = l;
            } else {
                pattern = Pattern::CrookedGrid;
                let (s, cs) = curvy_local(
                    p,
                    &mut rng,
                    85.0 * st.street_spacing,
                    22.0,
                    Some(180.0),
                    false,
                    140.0,
                    flow,
                );
                lay.streets = s;
                lay.culs = cs;
            }
        } else if d < 1500.0 {
            zone = Zone::Outer;
            if matches!(preset, Preset::Grid | Preset::Crossroads) && r < 0.4 {
                pattern = Pattern::LongBlockGrid;
                let (depth, len) = (75.0 * st.block_scale, 260.0 * st.block_scale);
                let ph = (rng.uniform(0.0, len), rng.uniform(0.0, depth));
                let (s, l) = grid_lines(
                    p,
                    flow.unwrap_or(main_ang),
                    depth,
                    len,
                    ph,
                    false,
                    origin_c,
                    14.0,
                    (st.jog_prob, st.jog),
                    &mut rng,
                );
                lay.streets = s;
                lay.lanes = l;
            } else if !sp.golf && r > 0.85 && area(p) > 150000.0 {
                zone = Zone::Park;
                pattern = Pattern::Golf;
                sp.golf = true;
                let (s, cs) = curvy_local(p, &mut rng, 1e9, 60.0, None, false, 200.0, flow);
                lay.streets = s;
                lay.culs = cs;
            } else {
                pattern = Pattern::Loops;
                let (s, cs) = curvy_local(
                    p,
                    &mut rng,
                    110.0 * st.street_spacing,
                    38.0,
                    Some(320.0),
                    r < st.cul_share,
                    150.0,
                    flow,
                );
                lay.streets = s;
                lay.culs = cs;
            }
        } else {
            zone = Zone::Outer;
            let entries: Vec<&[Pt]> = big
                .iter()
                .filter(|e| dist_ring_line(p, e) < 3.0)
                .map(|e| e.as_slice())
                .collect();
            let pod = if r < st.pod_share && !entries.is_empty() {
                pods(p, &entries, &mut rng)
            } else {
                None
            };
            if let Some(l) = pod {
                pattern = Pattern::Pods;
                is_pod = true;
                lay = l;
            } else {
                pattern = Pattern::Loops;
                let (s, cs) = curvy_local(
                    p,
                    &mut rng,
                    120.0 * st.street_spacing,
                    42.0,
                    None,
                    true,
                    150.0,
                    flow,
                );
                lay.streets = s;
                lay.culs = cs;
            }
        }
        if st.version >= 3 && matches!(zone, Zone::Inner | Zone::Outer) && junctions::bends(pattern)
        {
            lay.streets = lay
                .streets
                .iter()
                .map(|l| junctions::bend_with_ground(l, p, terrain))
                .collect();
            lay.lanes = lay
                .lanes
                .iter()
                .map(|l| junctions::bend_with_ground(l, p, terrain))
                .collect();
        }
        let v6_extra_park = st.version >= 6
            && matches!(zone, Zone::Outer)
            && !matches!(
                extra.style,
                Some(Preset::Valley | Preset::Coast | Preset::Mesa | Preset::LakeTown)
            )
            && d > 1100.0
            && !on_flat
            && lake.is_none_or(|l| dist_pt_ring(c, &l.ring(0.0)) > 240.0)
            && {
                let mut prng = Rng::new(seed ^ 0x9a4c, ai as u64 + 17);
                let near_river = (c.y - river.y(c.x.clamp(0.0, S))).abs() < 260.0;
                prng.f64() < if near_river { 0.22 } else { 0.10 }
            };
        if zone != Zone::Park && ((rng.f64() < 0.05 && d > 600.0 && !on_flat) || v6_extra_park) {
            zone = Zone::Park;
            pattern = Pattern::Park;
            is_pod = false;
            lay = Layout::default();
        }
        let has_streets = !lay.streets.is_empty();
        additions.push(Addition {
            polygon: p.clone(),
            zone,
            pattern,
            distance: d,
            entrances: lay.entrances.clone(),
        });
        for s in lay.streets {
            drafts.push(Draft {
                line: s,
                class: street_class,
                tag: Tag::Interior,
                addition: ai,
            });
        }
        for l in lay.lanes {
            drafts.push(Draft {
                line: l,
                class: RoadClass::Alley,
                tag: Tag::Interior,
                addition: ai,
            });
        }
        for q in lay.culs {
            drafts.push(Draft {
                line: q,
                class: RoadClass::Local,
                tag: Tag::Cul,
                addition: ai,
            });
        }
        if !is_pod && (zone != Zone::Park || has_streets) {
            borders_wanted.push(ai);
        }
    }

    trim_covered_interiors(&mut drafts);
    add_border_streets(&mut drafts, &additions, &borders_wanted);
    connect_ends(&mut drafts, st.version >= 2);
    if st.version >= 2 {
        // trimming can leave a stub of a street with no length: it is not a road
        drafts.retain(|d| !is_street(d) || (d.line.len() >= 2 && length(&d.line) >= 4.0));
    }
    join_stranded(&mut drafts, &mut additions, river, relief);
    promote_collectors(&mut drafts, st.collector_len);
    if st.version >= 3 {
        let mut wet = vec![river.band(-90.0, 90.0)];
        if let Some(l) = lake {
            wet.push(l.ring(70.0));
        }
        wet.extend(extra.wet.iter().cloned());
        let mut rng3 = Rng::new(seed, 0x3d03);
        junctions::link_culs(&mut drafts, &additions);
        junctions::through_collectors(&mut drafts, 1300.0);
        junctions::roundabouts(&mut drafts, terrain, &wet, &mut rng3);
        junctions::ramps(&mut drafts, terrain, &wet);
    }
    Built { drafts, additions }
}

/// A grid street that happens to run along a skeleton road, or along a street of the next
/// addition over, is not a second road: cut it away.
fn trim_covered_interiors(drafts: &mut Vec<Draft>) {
    let mut cover = SegIndex::new(S, 64.0);
    for (i, d) in drafts.iter().enumerate() {
        if d.tag == Tag::Skeleton {
            cover.add_line(&d.line, i as u32);
        }
    }
    let mut out: Vec<Draft> = Vec::with_capacity(drafts.len());
    for d in drafts.drain(..) {
        if d.tag == Tag::Skeleton {
            out.push(d);
            continue;
        }
        for piece in uncovered_pieces(&d.line, &cover, 2.5, 1.5) {
            let piece = dedup(&piece);
            if length(&piece) >= 12.0 {
                cover.add_line(&piece, u32::MAX);
                out.push(Draft {
                    line: piece,
                    ..d.clone()
                });
            }
        }
    }
    *drafts = out;
}

/// Addition edges become streets, except where a bigger road, rail, the map edge or an earlier
/// street already runs there.
fn add_border_streets(drafts: &mut Vec<Draft>, additions: &[Addition], wanted: &[usize]) {
    let mut cover = SegIndex::new(S, 64.0);
    for (i, d) in drafts.iter().enumerate() {
        cover.add_line(&d.line, i as u32);
    }
    for e in [
        vec![pt(0.0, HWY_Y), pt(0.0, S)],
        vec![pt(S, HWY_Y), pt(S, S)],
        vec![pt(0.0, S), pt(S, S)],
        vec![pt(0.0, HWY_Y), pt(S, HWY_Y)],
    ] {
        cover.add_line(&e, u32::MAX - 1);
    }
    for &ai in wanted {
        let ring = closed(&additions[ai].polygon);
        for piece in uncovered_pieces(&ring, &cover, 2.5, 1.5) {
            let piece = dedup(&piece);
            if length(&piece) < 12.0 {
                continue;
            }
            cover.add_line(&piece, u32::MAX);
            drafts.push(Draft {
                line: piece,
                class: RoadClass::Local,
                tag: Tag::Border,
                addition: ai,
            });
        }
    }
}

fn is_street(d: &Draft) -> bool {
    matches!(
        d.class,
        RoadClass::Local | RoadClass::Alley | RoadClass::Collector
    )
}

/// Every street end must sit on another road or be a cul-de-sac tip. Snap near misses, extend
/// short gaps along the street, drop what cannot be tied in. From generator version 2 the
/// railway is not a road: an end on the track crosses it to the road beyond, or, when there is
/// none, the street stops short of the track in a turning bulb.
fn connect_ends(drafts: &mut Vec<Draft>, v2: bool) {
    for _pass in 0..6 {
        // `idx` holds what a street may end on; `all` also holds the railway, which a street
        // may cross but never run along
        let mut idx = SegIndex::new(S, 64.0);
        let mut all = SegIndex::new(S, 64.0);
        for (i, d) in drafts.iter().enumerate() {
            if v2 {
                all.add_line(&d.line, i as u32);
                if d.class == RoadClass::Rail {
                    continue;
                }
            }
            idx.add_line(&d.line, i as u32);
        }
        let all = if v2 { &all } else { &idx };
        let mut changed = false;
        let mut dead: Vec<usize> = Vec::new();
        for i in 0..drafts.len() {
            if !is_street(&drafts[i]) {
                continue;
            }
            let l = &drafts[i].line;
            if l.len() < 2 || l[0].dist(*l.last().unwrap()) < 1e-6 {
                continue;
            }
            let ends: [bool; 2] = [true, false];
            let mut line = l.clone();
            let mut failed: Vec<bool> = Vec::new();
            for &front in &ends {
                if drafts[i].tag == Tag::Cul && !front {
                    continue;
                }
                let e = if front {
                    line[0]
                } else {
                    *line.last().unwrap()
                };
                if idx.nearest(e, 1.2, Some(i as u32)).is_some() {
                    continue;
                }
                let dir = if front {
                    (line[0] - line[1]).unit()
                } else {
                    (line[line.len() - 1] - line[line.len() - 2]).unit()
                };
                // a ray along the street first, then the closest road
                let target = idx
                    .nearest(e, 12.0, Some(i as u32))
                    .map(|h| h.pt)
                    .or_else(|| {
                        ray_hit(drafts, i, e, dir, 90.0, v2).filter(|t| {
                            // never run the extension along another road
                            [0.25, 0.5, 0.75]
                                .iter()
                                .all(|f| all.nearest(e.lerp(*t, *f), 1.5, Some(i as u32)).is_none())
                        })
                    })
                    .or_else(|| idx.nearest(e, 22.0, Some(i as u32)).map(|h| h.pt));
                match target {
                    Some(t) if own_overshoot(&line, t, front) => {
                        // the street ran a little past the road: cut the overshoot off
                        line = trim_end_to(&line, t, front);
                        changed = true;
                    }
                    Some(t) => {
                        if front {
                            line.insert(0, t);
                        } else {
                            line.push(t);
                        }
                        changed = true;
                    }
                    None => failed.push(front),
                }
            }
            let bulb_ok = v2
                && failed.len() == 1
                && drafts[i].class == RoadClass::Local
                && drafts[i].tag != Tag::Cul
                && length(&line) > 70.0;
            if bulb_ok {
                // the loose end becomes a cul-de-sac tip, pulled back clear of the track
                if failed[0] {
                    line.reverse();
                }
                line = shorten_end(&line, 16.0);
                drafts[i].line = line;
                drafts[i].tag = Tag::Cul;
                changed = true;
            } else if !failed.is_empty() {
                dead.push(i);
                changed = true;
            } else {
                drafts[i].line = line;
            }
        }
        for &i in dead.iter().rev() {
            drafts.remove(i);
        }
        if !changed {
            break;
        }
    }
}

/// A short snap-to-road extension can form a tight hook on a collector that
/// runs nearly parallel to an arterial. Ease it over the first part of the
/// collector while retaining both the connection and the original alignment.
fn ease_collector_hooks(drafts: &mut [Draft]) {
    let mut roads = SegIndex::new(S, 64.0);
    let mut arterials = SegIndex::new(S, 64.0);
    for (i, road) in drafts.iter().enumerate() {
        roads.add_line(&road.line, i as u32);
        if road.class == RoadClass::Arterial {
            arterials.add_line(&road.line, i as u32);
        }
    }
    for (i, road) in drafts.iter_mut().enumerate() {
        if road.class != RoadClass::Collector
            || road.line.len() < 3
            || road.line[0].dist(*road.line.last().unwrap()) < 1e-6
        {
            continue;
        }
        for _ in 0..2 {
            if let Some(curve) = smooth_collector_mouth(&road.line, i as u32, &roads, &arterials) {
                road.line.splice(1..2, curve);
            }
            road.line.reverse();
        }
    }
}

fn smooth_collector_mouth(
    line: &[Pt],
    owner: u32,
    roads: &SegIndex,
    arterials: &SegIndex,
) -> Option<Vec<Pt>> {
    let (mouth, bend, outer) = (line[0], line[1], line[2]);
    let hook = bend - mouth;
    let block = outer - bend;
    let direction = block.unit();
    if !(0.6..=9.0).contains(&hook.len()) || block.len() < 28.0 || hook.unit().dot(direction) > 0.72
    {
        return None;
    }
    let arterial = arterials.nearest(mouth, 0.6, None)?.owner;
    if !arterials.any_parallel(mouth, 0.6, direction, 0.5) {
        return None;
    }
    let control = bend + direction * 12.0;
    let end = bend + direction * 26.0;
    let clear = |point: Pt| {
        let mut occupied = false;
        roads.for_each_within(point, 0.8, |_, id| {
            occupied |= id != owner && id != arterial
        });
        !occupied
    };
    // Keep junctions on the replaced stretch intact, and introduce no road
    // crossings on the new curve. Mouth and outer segment stay exactly put.
    let curve = |t: f64| mouth.lerp(control, t).lerp(control.lerp(end, t), t);
    if !(1..=6).all(|i| clear(mouth.lerp(bend, f64::from(i) / 6.0)))
        || !(0..=24).all(|i| clear(bend.lerp(end, f64::from(i) / 24.0)))
        || !(1..=24).all(|i| clear(curve(f64::from(i) / 24.0)))
    {
        return None;
    }
    Some((1..=12).map(|i| curve(f64::from(i) / 12.0)).collect())
}

/// The line with `by` metres cut off its last end.
fn shorten_end(line: &[Pt], by: f64) -> Vec<Pt> {
    let keep = (length(line) - by).max(1.0);
    let mut out: Vec<Pt> = vec![line[0]];
    let mut acc = 0.0;
    for w in line.windows(2) {
        let seg = w[0].dist(w[1]);
        if acc + seg >= keep {
            out.push(w[0].lerp(w[1], (keep - acc) / seg.max(1e-9)));
            return dedup(&out);
        }
        acc += seg;
        out.push(w[1]);
    }
    dedup(&out)
}

/// True when `t` lies on the street itself, near the given end (an overshoot past a crossing road).
fn own_overshoot(line: &[Pt], t: Pt, front: bool) -> bool {
    let (along, dist, _) = crate::geom::project(line, t);
    let total = length(line);
    let from_end = if front { along } else { total - along };
    dist < 0.3 && from_end > 0.2 && from_end < 20.0
}

fn trim_end_to(line: &[Pt], t: Pt, front: bool) -> Vec<Pt> {
    let (along, _, _) = crate::geom::project(line, t);
    let total = length(line);
    let mut out: Vec<Pt> = Vec::new();
    let mut acc = 0.0;
    if front {
        out.push(t);
        for w in line.windows(2) {
            acc += w[0].dist(w[1]);
            if acc > along + 1e-9 {
                out.push(w[1]);
            }
        }
    } else {
        for w in line.windows(2) {
            if acc < along - 1e-9 {
                out.push(w[0]);
            }
            acc += w[0].dist(w[1]);
        }
        out.push(t);
        let _ = total;
    }
    dedup(&out)
}

/// First other road met walking from `from` along `dir` for up to `max` metres.
fn ray_hit(
    drafts: &[Draft],
    own: usize,
    from: Pt,
    dir: Pt,
    max: f64,
    skip_rail: bool,
) -> Option<Pt> {
    let end = from + dir * max;
    let mut best: Option<(f64, Pt)> = None;
    let (lo, hi) = (
        pt(from.x.min(end.x) - 1.0, from.y.min(end.y) - 1.0),
        pt(from.x.max(end.x) + 1.0, from.y.max(end.y) + 1.0),
    );
    for (j, d) in drafts.iter().enumerate() {
        if j == own || (skip_rail && d.class == RoadClass::Rail) {
            continue;
        }
        let (blo, bhi) = bbox(&d.line);
        if bhi.x < lo.x || blo.x > hi.x || bhi.y < lo.y || blo.y > hi.y {
            continue;
        }
        for w in d.line.windows(2) {
            if let Some((t, _)) = crate::geom::seg_intersect(from, end, w[0], w[1])
                && best.is_none_or(|b| t * max < b.0)
            {
                best = Some((t * max, from + dir * (t * max)));
            }
        }
    }
    best.map(|b| b.1)
}

/// Long continuous addition-edge streets become collectors.
fn promote_collectors(drafts: &mut [Draft], min_len: f64) {
    let border: Vec<usize> = (0..drafts.len())
        .filter(|&i| drafts[i].tag == Tag::Border && drafts[i].class == RoadClass::Local)
        .collect();
    let n = border.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], x: usize) -> usize {
        let mut r = x;
        while p[r] != r {
            r = p[r];
        }
        let mut c = x;
        while p[c] != r {
            let nx = p[c];
            p[c] = r;
            c = nx;
        }
        r
    }
    // ends: (point, outgoing direction, owner)
    let mut ends: Vec<(Pt, Pt, usize)> = Vec::new();
    for (k, &i) in border.iter().enumerate() {
        let l = &drafts[i].line;
        ends.push((l[0], (l[1] - l[0]).unit(), k));
        let m = l.len();
        ends.push((l[m - 1], (l[m - 2] - l[m - 1]).unit(), k));
    }
    for a in 0..ends.len() {
        let mut best: Option<(f64, usize)> = None;
        for b in 0..ends.len() {
            if ends[a].2 == ends[b].2 || ends[a].0.dist(ends[b].0) > 3.0 {
                continue;
            }
            let straight = -ends[a].1.dot(ends[b].1);
            if straight > 0.82 && best.is_none_or(|x| straight > x.0) {
                best = Some((straight, b));
            }
        }
        if let Some((_, b)) = best {
            let (ra, rb) = (find(&mut parent, ends[a].2), find(&mut parent, ends[b].2));
            if ra != rb {
                parent[ra] = rb;
            }
        }
    }
    let mut total: Vec<f64> = vec![0.0; n];
    for k in 0..n {
        let r = find(&mut parent, k);
        total[r] += length(&drafts[border[k]].line);
    }
    for k in 0..n {
        let r = find(&mut parent, k);
        if total[r] >= min_len {
            drafts[border[k]].class = RoadClass::Collector;
        }
    }
}

const ENTRANCE_MAX: f64 = 150.0;

/// Union-find over the non-rail drafts: roads that cross or touch share a component.
/// Returns the component id per draft (`usize::MAX` for rail).
fn components(drafts: &[Draft]) -> Vec<usize> {
    let mut idx = SegIndex::new(S, 64.0);
    for (i, d) in drafts.iter().enumerate() {
        if d.class != RoadClass::Rail {
            idx.add_line(&d.line, i as u32);
        }
    }
    let mut parent: Vec<usize> = (0..drafts.len()).collect();
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    for (i, d) in drafts.iter().enumerate() {
        if d.class == RoadClass::Rail {
            continue;
        }
        for p in sample_line(&d.line, 3.0) {
            idx.for_each_within(p, 1.6, |_, o| {
                let (a, b) = (find(&mut parent, i), find(&mut parent, o as usize));
                if a != b {
                    parent[a] = b;
                }
            });
        }
    }
    (0..drafts.len())
        .map(|i| {
            if drafts[i].class == RoadClass::Rail {
                usize::MAX
            } else {
                find(&mut parent, i)
            }
        })
        .collect()
}

fn sample_line(line: &[Pt], step: f64) -> Vec<Pt> {
    let mut out = vec![line[0]];
    for w in line.windows(2) {
        let n = ((w[0].dist(w[1]) / step).ceil() as usize).max(1);
        for k in 1..=n {
            out.push(w[0].lerp(w[1], k as f64 / n as f64));
        }
    }
    out
}

/// Every street must be reachable from the highway. A group of streets cut off from the rest
/// gets an entrance road to the nearest connected road when one is under 150 m away and dry;
/// otherwise its additions go back to farmland.
fn join_stranded(
    drafts: &mut Vec<Draft>,
    additions: &mut [Addition],
    river: &River,
    relief: Option<&Relief>,
) {
    let wet = river.band(-60.0, 60.0);
    for _round in 0..40 {
        let comp = components(drafts);
        let Some(main) = drafts.iter().position(|d| d.class == RoadClass::Highway) else {
            return;
        };
        let main_c = comp[main];
        // the stranded group holding the lowest-numbered draft
        let Some(first) = (0..drafts.len()).find(|&i| comp[i] != usize::MAX && comp[i] != main_c)
        else {
            return;
        };
        let group_c = comp[first];
        let members: Vec<usize> = (0..drafts.len()).filter(|&i| comp[i] == group_c).collect();
        let mut main_idx = SegIndex::new(S, 64.0);
        for (i, d) in drafts.iter().enumerate() {
            if comp[i] == main_c {
                main_idx.add_line(&d.line, i as u32);
            }
        }
        let mut all_idx = SegIndex::new(S, 64.0);
        for (i, d) in drafts.iter().enumerate() {
            if comp[i] != usize::MAX && comp[i] != main_c && comp[i] != group_c {
                all_idx.add_line(&d.line, i as u32);
            }
        }
        // shortest dry link from any point of the group to the connected network
        let mut best: Option<(f64, Pt, Pt)> = None;
        for &m in &members {
            if drafts[m].class == RoadClass::Alley {
                continue;
            }
            for p in sample_line(&drafts[m].line, 6.0) {
                if let Some(h) = main_idx.nearest(p, ENTRANCE_MAX, None)
                    && best.is_none_or(|b| h.dist < b.0)
                    && h.dist > 0.5
                {
                    // dry, and not running along some third road that is cut off too
                    let dry = [0.25, 0.5, 0.75].iter().all(|f| {
                        let q = p.lerp(h.pt, *f);
                        !point_in_ring(q, &wet)
                            && !relief.is_some_and(|r| r.forbids(q))
                            && all_idx.nearest(q, 3.0, None).is_none()
                    }) && relief.is_none_or(|r| {
                        // a long link must not cut across a ravine between its sample points
                        let k = (h.dist / 15.0).ceil() as usize;
                        (1..k).all(|i| !r.forbids(p.lerp(h.pt, i as f64 / k as f64)))
                    });
                    let ends_dry = !relief.is_some_and(|r| {
                        r.banned
                            .iter()
                            .any(|z| point_in_ring(p, z) || point_in_ring(h.pt, z))
                    });
                    if dry && ends_dry {
                        best = Some((h.dist, p, h.pt));
                    }
                }
            }
        }
        let owners: Vec<usize> = {
            let mut o: Vec<usize> = members
                .iter()
                .map(|&m| drafts[m].addition)
                .filter(|&a| a != usize::MAX)
                .collect();
            o.sort_unstable();
            o.dedup();
            o
        };
        if let Some((_, from, to)) = best {
            drafts.push(Draft {
                line: vec![from, to],
                class: RoadClass::Local,
                tag: Tag::Interior,
                addition: owners.first().copied().unwrap_or(usize::MAX),
            });
        } else {
            let gone: std::collections::HashSet<usize> = members.iter().copied().collect();
            let mut k = 0;
            drafts.retain(|_| {
                let keep = !gone.contains(&k);
                k += 1;
                keep
            });
            for ai in owners {
                if !drafts.iter().any(|d| d.addition == ai) {
                    additions[ai].zone = Zone::Farm;
                    additions[ai].pattern = Pattern::Farmland;
                    additions[ai].entrances.clear();
                }
            }
        }
    }
}
