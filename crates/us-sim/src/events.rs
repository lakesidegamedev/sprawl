//! Dynamic Mayor Dilemmas, timed city modifiers, and player-launched Campaigns.
//!
//! Persisted cleanly in the `EVNT` tagged save section so older saves open at
//! defaults. Unattended dilemmas expire harmlessly after `DILEMMA_EXPIRE_DAYS`
//! so headless/untended simulations remain deterministic and safe.

use crate::save::{R, Res, W};
use crate::*;

/// Earliest day a dilemma may appear.
pub const DILEMMA_MIN_DAY: i32 = 35;
/// Minimum residents before dilemmas begin.
pub const DILEMMA_MIN_POP: i64 = 120;
/// Days an unanswered dilemma waits before quietly expiring.
pub const DILEMMA_EXPIRE_DAYS: i32 = 45;

/// Player-triggered city initiatives with cost, timed bonus, and cooldown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Campaign {
    Festival,
    InfraSprint,
    GrowthDrive,
    Beautify,
}

impl Campaign {
    pub const ALL: [Campaign; 4] = [
        Campaign::Festival,
        Campaign::InfraSprint,
        Campaign::GrowthDrive,
        Campaign::Beautify,
    ];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Festival => "City Festival",
            Self::InfraSprint => "Infrastructure Sprint",
            Self::GrowthDrive => "Housing & Business Drive",
            Self::Beautify => "Green Beautification",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Festival => "Boosts approval (+8) and lifts shop demand & arrivals for 90 days.",
            Self::InfraSprint => "Doubles construction speed for new buildings for 90 days.",
            Self::GrowthDrive => "Draws a wave of settlers (+75) and speeds growth for 120 days.",
            Self::Beautify => "Lifts approval (+6) and civic pride across town for 120 days.",
        }
    }

    pub fn cost(self) -> i64 {
        match self {
            Self::Festival => 20_000,
            Self::InfraSprint => 35_000,
            Self::GrowthDrive => 30_000,
            Self::Beautify => 25_000,
        }
    }

    pub fn duration_days(self) -> i32 {
        match self {
            Self::Festival | Self::InfraSprint => 90,
            Self::GrowthDrive | Self::Beautify => 120,
        }
    }

    pub fn cooldown_days(self) -> i32 {
        match self {
            Self::Festival => 150,
            Self::InfraSprint => 180,
            Self::GrowthDrive => 180,
            Self::Beautify => 160,
        }
    }
}

/// Active timed city modifier shown in the HUD effect strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveEffect {
    pub id: u8,
    pub label: String,
    pub expires_day: i32,
    /// Approval delta in whole points.
    pub approval_bonus: i32,
    /// Growth / builder rate multiplier in percent (100 = normal).
    pub growth_pct: i32,
    /// Construction speed multiplier in percent (100 = normal, 200 = 2x).
    pub build_pct: i32,
    /// Monthly tax income multiplier in percent (100 = normal).
    pub income_pct: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct DilemmaChoice {
    pub label: &'static str,
    pub summary: &'static str,
    pub treasury_delta: i64,
    pub settlers: f64,
    pub approval_bonus: i32,
    pub growth_pct: i32,
    pub build_pct: i32,
    pub income_pct: i32,
    pub duration_days: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct DilemmaDef {
    pub id: u16,
    pub title: &'static str,
    pub body: &'static str,
    pub choices: [DilemmaChoice; 2],
}

#[allow(clippy::too_many_arguments)]
const fn ch(
    label: &'static str,
    summary: &'static str,
    treasury_delta: i64,
    settlers: f64,
    approval_bonus: i32,
    growth_pct: i32,
    build_pct: i32,
    income_pct: i32,
    duration_days: i32,
) -> DilemmaChoice {
    DilemmaChoice {
        label,
        summary,
        treasury_delta,
        settlers,
        approval_bonus,
        growth_pct,
        build_pct,
        income_pct,
        duration_days,
    }
}

pub const DILEMMAS: [DilemmaDef; 9] = [
    DilemmaDef {
        id: 1,
        title: "Tech Campus Bid",
        body: "A growing software firm wants tax incentives to build its regional HQ here.",
        choices: [
            ch(
                "Offer incentives",
                "-$20k, +90 settlers, +12% income (120d)",
                -20_000,
                90.0,
                2,
                120,
                100,
                112,
                120,
            ),
            ch(
                "Hold firm",
                "+$15k signing fee, steady growth",
                15_000,
                25.0,
                3,
                100,
                100,
                100,
                60,
            ),
        ],
    },
    DilemmaDef {
        id: 2,
        title: "Historic Main Street",
        body: "Developers want to replace brick storefronts with modern high-rises.",
        choices: [
            ch(
                "Preserve heritage",
                "+8 approval, +35 settlers (120d)",
                -8_000,
                35.0,
                8,
                105,
                100,
                100,
                120,
            ),
            ch(
                "Approve high-rises",
                "+$25k, 1.5x build speed (90d)",
                25_000,
                40.0,
                -4,
                115,
                150,
                106,
                90,
            ),
        ],
    },
    DilemmaDef {
        id: 3,
        title: "Waterfront Night Market",
        body: "Vendors propose lighting up the riverfront every weekend.",
        choices: [
            ch(
                "Fund boardwalk lights",
                "-$10k, +6 approval, +8% income (120d)",
                -10_000,
                30.0,
                6,
                110,
                100,
                108,
                120,
            ),
            ch(
                "Private sponsorship",
                "+$6k, +2 approval (90d)",
                6_000,
                10.0,
                2,
                100,
                100,
                103,
                90,
            ),
        ],
    },
    DilemmaDef {
        id: 4,
        title: "Summer Music Festival",
        body: "A regional promoter wants to host a three-day concert in town.",
        choices: [
            ch(
                "Host the festival",
                "-$12k, +9 approval, +60 settlers (90d)",
                -12_000,
                60.0,
                9,
                115,
                100,
                108,
                90,
            ),
            ch(
                "Decline permits",
                "Keep streets quiet, +$5k reserve",
                5_000,
                0.0,
                -2,
                100,
                100,
                100,
                60,
            ),
        ],
    },
    DilemmaDef {
        id: 5,
        title: "Drought Water Compact",
        body: "Dry weather has regional towns negotiating shared water quotas.",
        choices: [
            ch(
                "Upgrade conservation",
                "-$18k, +5 approval, +5% growth (120d)",
                -18_000,
                0.0,
                5,
                105,
                100,
                100,
                120,
            ),
            ch(
                "Sell surplus water",
                "+$28k now, -4 approval (90d)",
                28_000,
                0.0,
                -4,
                95,
                100,
                100,
                90,
            ),
        ],
    },
    DilemmaDef {
        id: 6,
        title: "Transit Bond Referendum",
        body: "Commuters want faster tram and bus expansion before traffic climbs.",
        choices: [
            ch(
                "Back transit expansion",
                "-$22k, +7 approval, 1.3x build (120d)",
                -22_000,
                35.0,
                7,
                110,
                130,
                105,
                120,
            ),
            ch(
                "Defer until next year",
                "Save treasury now, -3 approval",
                0,
                0.0,
                -3,
                100,
                100,
                100,
                90,
            ),
        ],
    },
    DilemmaDef {
        id: 7,
        title: "Rival Poaching Bid",
        body: "A neighbouring town is courting your local workshops with lower taxes.",
        choices: [
            ch(
                "Match relocation grants",
                "-$16k, +10% income (120d)",
                -16_000,
                45.0,
                3,
                112,
                100,
                110,
                120,
            ),
            ch(
                "Pitch quality of life",
                "+6 approval, steady budget",
                0,
                20.0,
                6,
                104,
                100,
                100,
                90,
            ),
        ],
    },
    DilemmaDef {
        id: 8,
        title: "Storm Relief Drive",
        body: "Heavy squalls damaged rooftops across the edge of town.",
        choices: [
            ch(
                "Rapid rebuild fund",
                "-$15k, +9 approval, 1.6x build (90d)",
                -15_000,
                15.0,
                9,
                105,
                160,
                100,
                90,
            ),
            ch(
                "Lean on insurance",
                "Zero cost, slower repairs",
                0,
                0.0,
                -2,
                95,
                100,
                100,
                60,
            ),
        ],
    },
    DilemmaDef {
        id: 9,
        title: "Downtown Film Shoot",
        body: "A studio wants to film a blockbuster chase down Main Street.",
        choices: [
            ch(
                "Close Main Street",
                "+$30k fees, +4 approval, +40 settlers",
                30_000,
                40.0,
                4,
                108,
                100,
                105,
                90,
            ),
            ch(
                "Weekend filming only",
                "+$12k fees, +6 approval",
                12_000,
                15.0,
                6,
                102,
                100,
                102,
                60,
            ),
        ],
    },
];

pub const DILEMMAS_PART2: [DilemmaDef; 9] = [
    DilemmaDef {
        id: 10,
        title: "University Endowment",
        body: "Alumni want to fund a research annex near the civic district.",
        choices: [
            ch(
                "Match endowment",
                "-$24k, +7 approval, +12% growth (150d)",
                -24_000,
                65.0,
                7,
                112,
                100,
                108,
                150,
            ),
            ch(
                "Accept smaller grant",
                "+$10k, +3 approval (90d)",
                10_000,
                20.0,
                3,
                104,
                100,
                102,
                90,
            ),
        ],
    },
    DilemmaDef {
        id: 11,
        title: "Green Canopy Initiative",
        body: "Volunteers offer to plant boulevards of shade trees across town.",
        choices: [
            ch(
                "Fund city-wide trees",
                "-$9k, +8 approval (150d)",
                -9_000,
                25.0,
                8,
                105,
                100,
                100,
                150,
            ),
            ch(
                "Park plots only",
                "-$2k, +3 approval (90d)",
                -2_000,
                5.0,
                3,
                100,
                100,
                100,
                90,
            ),
        ],
    },
    DilemmaDef {
        id: 12,
        title: "Affordable Housing Pact",
        body: "Rising rents are squeezing newcomers looking to settle near downtown.",
        choices: [
            ch(
                "Streamline permits",
                "-$14k, +110 settlers, 1.4x build (120d)",
                -14_000,
                110.0,
                6,
                120,
                140,
                100,
                120,
            ),
            ch(
                "Keep zoning strict",
                "+4 approval, +8% income (90d)",
                0,
                10.0,
                4,
                96,
                100,
                108,
                90,
            ),
        ],
    },
    DilemmaDef {
        id: 13,
        title: "Freight Logistics Boom",
        body: "Regional carriers want to route extra shipments through your town.",
        choices: [
            ch(
                "Expand loading yards",
                "+$35k revenue, -3 approval, +10% income",
                35_000,
                30.0,
                -3,
                110,
                100,
                110,
                120,
            ),
            ch(
                "Cap heavy trucks",
                "+5 approval, calm streets",
                0,
                10.0,
                5,
                100,
                100,
                100,
                90,
            ),
        ],
    },
    DilemmaDef {
        id: 14,
        title: "Grid Modernization",
        body: "Engineers propose smart relays to cut outages and peak losses.",
        choices: [
            ch(
                "Install smart relays",
                "-$20k, +1.35x build speed, +6% income",
                -20_000,
                20.0,
                4,
                108,
                135,
                106,
                120,
            ),
            ch(
                "Patch existing lines",
                "-$4k, steady grid",
                -4_000,
                0.0,
                1,
                100,
                100,
                100,
                60,
            ),
        ],
    },
    DilemmaDef {
        id: 15,
        title: "Industrial Automation",
        body: "Local factories ask for permits to expand into clean robotics.",
        choices: [
            ch(
                "Back modernization",
                "-$15k, +14% income (150d)",
                -15_000,
                40.0,
                2,
                112,
                120,
                114,
                150,
            ),
            ch(
                "Protect legacy jobs",
                "+6 approval (90d)",
                0,
                15.0,
                6,
                102,
                100,
                98,
                90,
            ),
        ],
    },
    DilemmaDef {
        id: 16,
        title: "Regional Rail Express",
        body: "A commuter rail operator offers faster weekend stops at your depot.",
        choices: [
            ch(
                "Co-fund platform work",
                "-$18k, +80 settlers, +8 approval",
                -18_000,
                80.0,
                8,
                115,
                100,
                106,
                120,
            ),
            ch(
                "Wait for ridership",
                "Save funds for later",
                0,
                0.0,
                -1,
                100,
                100,
                100,
                60,
            ),
        ],
    },
    DilemmaDef {
        id: 17,
        title: "Artisan Market Square",
        body: "Craft makers want a pedestrian plaza near the central blocks.",
        choices: [
            ch(
                "Build plaza kiosks",
                "-$11k, +7 approval, +7% income (120d)",
                -11_000,
                35.0,
                7,
                108,
                100,
                107,
                120,
            ),
            ch(
                "Run pop-up stalls",
                "+$7k permits, +3 approval",
                7_000,
                10.0,
                3,
                102,
                100,
                102,
                90,
            ),
        ],
    },
    DilemmaDef {
        id: 18,
        title: "Founders' Centennial Gala",
        body: "Civic leaders want to celebrate your city's progress with a grand gala.",
        choices: [
            ch(
                "Throw the grand gala",
                "-$15k, +12 approval, +70 settlers",
                -15_000,
                70.0,
                12,
                115,
                100,
                106,
                120,
            ),
            ch(
                "Modest town picnic",
                "-$3k, +5 approval",
                -3_000,
                20.0,
                5,
                105,
                100,
                100,
                90,
            ),
        ],
    },
];

pub fn all_dilemmas() -> impl Iterator<Item = &'static DilemmaDef> {
    DILEMMAS.iter().chain(DILEMMAS_PART2.iter())
}

pub fn dilemma_by_id(id: u16) -> Option<&'static DilemmaDef> {
    all_dilemmas().find(|d| d.id == id)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EventState {
    pub pending: Option<(u16, i32)>,
    pub next_dilemma_day: i32,
    pub dilemmas_resolved: u32,
    pub campaigns_run: u32,
    pub last_campaign_day: [i32; 4],
    pub effects: Vec<ActiveEffect>,
    pub seen_mask: u32,
}

impl Sim {
    pub fn pending_dilemma(&self) -> Option<(&'static DilemmaDef, i32)> {
        let (id, due) = self.ev.pending?;
        Some((dilemma_by_id(id)?, (due - self.day).max(0)))
    }
    pub fn active_effects(&self) -> &[ActiveEffect] {
        &self.ev.effects
    }
    pub fn dilemmas_resolved(&self) -> u32 {
        self.ev.dilemmas_resolved
    }
    pub fn campaigns_run(&self) -> u32 {
        self.ev.campaigns_run
    }

    pub fn campaign_cooldown_left(&self, c: Campaign) -> i32 {
        let last = self.ev.last_campaign_day[c.index()];
        if last == 0 {
            0
        } else {
            (last + c.cooldown_days() - self.day).max(0)
        }
    }
    pub fn event_growth_mult(&self) -> f64 {
        let pct: i32 = self.ev.effects.iter().map(|e| e.growth_pct - 100).sum();
        (100 + pct).clamp(70, 220) as f64 / 100.0
    }
    pub fn event_approval_bonus(&self) -> f64 {
        self.ev
            .effects
            .iter()
            .map(|e| e.approval_bonus)
            .sum::<i32>()
            .clamp(-15, 25) as f64
    }
    pub fn event_build_speed_bonus(&self) -> i32 {
        let pct: i32 = self.ev.effects.iter().map(|e| e.build_pct - 100).sum();
        (pct / 100).clamp(0, 2)
    }
    pub fn event_income_mult(&self) -> f64 {
        let pct: i32 = self.ev.effects.iter().map(|e| e.income_pct - 100).sum();
        (100 + pct).clamp(80, 160) as f64 / 100.0
    }
    pub fn choose_dilemma(&mut self, choice_idx: usize) -> Result<String, &'static str> {
        let (id, _) = self.ev.pending.ok_or("No dilemma is waiting.")?;
        let def = dilemma_by_id(id).ok_or("Unknown dilemma.")?;
        let c = def.choices.get(choice_idx).ok_or("Invalid choice.")?;
        self.ev.pending = None;
        self.ev.dilemmas_resolved += 1;
        self.ev.next_dilemma_day =
            self.day + 80 + (roll(self.seed ^ 0x51a7, self.day as u64, 9) * 40.0) as i32;
        if c.treasury_delta != 0 {
            self.treasury += c.treasury_delta;
        }
        if c.settlers > 0.0 {
            let cur = self.queue.get(Class::Homes);
            self.queue.set(Class::Homes, cur + c.settlers);
        }
        if c.duration_days > 0 {
            self.ev.effects.push(ActiveEffect {
                id: id as u8,
                label: def.title.to_string(),
                expires_day: self.day + c.duration_days,
                approval_bonus: c.approval_bonus,
                growth_pct: c.growth_pct,
                build_pct: c.build_pct,
                income_pct: c.income_pct,
            });
        }
        let msg = format!("{}: {}", def.title, c.label);
        self.log(EventKind::Civic, msg.clone(), None);
        Ok(msg)
    }
    pub fn dismiss_dilemma(&mut self) {
        if self.ev.pending.take().is_some() {
            self.ev.next_dilemma_day = self.day + 65;
        }
    }
    pub fn launch_campaign(&mut self, c: Campaign) -> Result<(), &'static str> {
        if self.campaign_cooldown_left(c) > 0 {
            return Err("That initiative is still cooling down.");
        }
        if !self.rules.unlimited_money && self.treasury < c.cost() {
            return Err("Not enough money in the treasury.");
        }
        self.charge(c.cost());
        self.ev.last_campaign_day[c.index()] = self.day.max(1);
        self.ev.campaigns_run += 1;
        let (approval, growth, build, income, settlers) = match c {
            Campaign::Festival => (8, 120, 100, 108, 35.0),
            Campaign::InfraSprint => (2, 105, 200, 100, 0.0),
            Campaign::GrowthDrive => (3, 140, 115, 104, 75.0),
            Campaign::Beautify => (6, 108, 100, 102, 15.0),
        };
        if settlers > 0.0 {
            let cur = self.queue.get(Class::Homes);
            self.queue.set(Class::Homes, cur + settlers);
        }
        self.ev.effects.push(ActiveEffect {
            id: 200 + c.index() as u8,
            label: c.label().to_string(),
            expires_day: self.day + c.duration_days(),
            approval_bonus: approval,
            growth_pct: growth,
            build_pct: build,
            income_pct: income,
        });
        self.log(EventKind::Civic, format!("Launched {}.", c.label()), None);
        Ok(())
    }

    pub(crate) fn step_events(&mut self) {
        let day = self.day;
        self.ev.effects.retain(|e| e.expires_day > day);
        if let Some((_, due)) = self.ev.pending {
            if day >= due {
                self.ev.pending = None;
                self.ev.next_dilemma_day = day + 75;
            }
            return;
        }
        if day < DILEMMA_MIN_DAY || self.population() < DILEMMA_MIN_POP {
            return;
        }
        if self.ev.next_dilemma_day == 0 {
            self.ev.next_dilemma_day =
                day + 15 + (roll(self.seed ^ 0xd11e, day as u64, 3) * 25.0) as i32;
        }
        if day < self.ev.next_dilemma_day {
            return;
        }
        let total = 18u32;
        let pick = (roll(
            self.seed ^ 0x7777,
            day as u64,
            self.ev.dilemmas_resolved as u64,
        ) * total as f64) as u32
            % total;
        let mut chosen = pick;
        for step in 0..total {
            let idx = (pick + step) % total;
            if self.ev.seen_mask & (1 << idx) == 0 {
                chosen = idx;
                break;
            }
        }
        self.ev.seen_mask |= 1 << chosen;
        if self.ev.seen_mask == (1 << total) - 1 {
            self.ev.seen_mask = 0;
        }
        let id = (chosen + 1) as u16;
        self.ev.pending = Some((id, day + DILEMMA_EXPIRE_DAYS));
        if let Some(d) = dilemma_by_id(id) {
            self.log(
                EventKind::Civic,
                format!("Decision waiting: {}", d.title),
                None,
            );
        }
    }

    pub(crate) fn save_events(&self, w: &mut W) {
        match self.ev.pending {
            Some((id, due)) => {
                w.bool(true);
                w.u32(u32::from(id));
                w.i32(due);
            }
            None => w.bool(false),
        }
        w.i32(self.ev.next_dilemma_day);
        w.u32(self.ev.dilemmas_resolved);
        w.u32(self.ev.campaigns_run);
        for d in self.ev.last_campaign_day {
            w.i32(d);
        }
        w.u32(self.ev.seen_mask);
        w.usize(self.ev.effects.len());
        for e in &self.ev.effects {
            w.u8(e.id);
            w.str(&e.label);
            w.i32(e.expires_day);
            w.i32(e.approval_bonus);
            w.i32(e.growth_pct);
            w.i32(e.build_pct);
            w.i32(e.income_pct);
        }
    }

    pub(crate) fn load_events(&mut self, r: &mut R) -> Res<()> {
        self.ev.pending = if r.bool()? {
            Some((u16::try_from(r.u32()?).unwrap_or(0), r.i32()?))
        } else {
            None
        };
        self.ev.next_dilemma_day = r.i32()?;
        self.ev.dilemmas_resolved = r.u32()?;
        self.ev.campaigns_run = r.u32()?;
        for d in &mut self.ev.last_campaign_day {
            *d = r.i32()?;
        }
        self.ev.seen_mask = r.u32()?;
        let n = r.usize()?;
        self.ev.effects.clear();
        for _ in 0..n {
            self.ev.effects.push(ActiveEffect {
                id: r.u8()?,
                label: r.str()?,
                expires_day: r.i32()?,
                approval_bonus: r.i32()?,
                growth_pct: r.i32()?,
                build_pct: r.i32()?,
                income_pct: r.i32()?,
            });
        }
        Ok(())
    }

    pub(crate) fn events_hash(&self, f: &mut dyn FnMut(u64)) {
        f(self
            .ev
            .pending
            .map_or(0, |(id, due)| ((id as u64) << 32) | due as u32 as u64));
        f(self.ev.next_dilemma_day as u64);
        f(self.ev.dilemmas_resolved as u64);
        f(self.ev.campaigns_run as u64);
        for d in self.ev.last_campaign_day {
            f(d as u64);
        }
        f(self.ev.seen_mask as u64);
        f(self.ev.effects.len() as u64);
        for e in &self.ev.effects {
            f(e.id as u64);
            f(e.expires_day as u64);
            f(e.build_pct as u64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use us_gen::{Preset, generate};

    fn test_sim() -> Sim {
        let town = generate(Preset::Grid, 7);
        let hall = hall_sites(&town)[0];
        Sim::new(&town, hall, 1)
    }

    #[test]
    fn dilemma_catalog_and_campaigns_are_complete() {
        assert_eq!(all_dilemmas().count(), 18);
        assert_eq!(Campaign::ALL.len(), 4);
        let mut s = test_sim();
        assert!(s.pending_dilemma().is_none());
        // Force a dilemma and resolve choice 0.
        s.ev.pending = Some((1, s.day + DILEMMA_EXPIRE_DAYS));
        let (def, due) = s.pending_dilemma().unwrap();
        assert_eq!(def.id, 1);
        assert_eq!(due, DILEMMA_EXPIRE_DAYS);
        let cash_before = s.treasury;
        s.choose_dilemma(0).unwrap();
        assert_eq!(s.dilemmas_resolved(), 1);
        assert_eq!(s.treasury, cash_before + def.choices[0].treasury_delta);
        assert!(!s.active_effects().is_empty());
        assert!(s.event_growth_mult() > 1.0);
    }

    #[test]
    fn campaign_cooldown_cost_and_save_round_trip() {
        let mut s = test_sim();
        let before = s.treasury;
        s.launch_campaign(Campaign::InfraSprint).unwrap();
        assert_eq!(s.treasury, before - Campaign::InfraSprint.cost());
        assert_eq!(s.event_build_speed_bonus(), 1);
        assert!(s.campaign_cooldown_left(Campaign::InfraSprint) > 0);
        assert!(s.launch_campaign(Campaign::InfraSprint).is_err());

        let bytes = s.save();
        let loaded = Sim::load(&bytes).unwrap();
        assert_eq!(loaded.campaigns_run(), 1);
        assert_eq!(loaded.event_build_speed_bonus(), 1);
        assert_eq!(loaded.active_effects(), s.active_effects());

        // Fast-forward past duration so timed effect expires cleanly.
        for _ in 0..(Campaign::InfraSprint.duration_days() + 2) {
            s.day += 1;
            s.step_events();
        }
        assert_eq!(s.event_build_speed_bonus(), 0);
    }
}
