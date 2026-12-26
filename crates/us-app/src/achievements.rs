//! Urban Sprawl achievement catalog and Lakeside Launcher snapshot tracker.
//!
//! Keeps earned timestamps in `achievements-earned.json` beside saved games so
//! unlocks survive across cities and sessions, and exports schema-1 snapshots
//! to `LAKESIDE_ACHIEVEMENTS_FILE` when launched via Lakeside Launcher.

use std::path::PathBuf;
use us_lakeside::{
    AchievementEntry, AchievementSnapshot, EarnedStore, export_snapshot_from_env, now_utc_iso8601,
};
use us_sim::Sim;

const STORE_FILE: &str = "achievements-earned.json";

#[derive(Clone, Copy)]
struct Def {
    id: &'static str,
    name: &'static str,
    description: &'static str,
}

const GOAL_DEFS: [Def; 10] = [
    Def {
        id: "goal-settle",
        name: "First Settlement",
        description: "Grow a town to 300 residents.",
    },
    Def {
        id: "goal-water",
        name: "Clean Water",
        description: "Build a water tower to unlock further growth.",
    },
    Def {
        id: "goal-school",
        name: "First Bell",
        description: "Build a school for your residents.",
    },
    Def {
        id: "goal-budget",
        name: "City Treasurer",
        description: "Adjust a department budget or tax rate.",
    },
    Def {
        id: "goal-grow",
        name: "Growing Town",
        description: "Reach 1,000 residents.",
    },
    Def {
        id: "goal-policy",
        name: "Civic Charter",
        description: "Pass an ordinance or draw a district.",
    },
    Def {
        id: "goal-utilities",
        name: "Modern Utilities",
        description: "Open both a power plant and a clinic.",
    },
    Def {
        id: "goal-service-upgrade",
        name: "Second Tier",
        description: "Expand a civic service to tier 2.",
    },
    Def {
        id: "goal-district-centre",
        name: "District Centre",
        description: "Reach 3,000 residents with balanced books and room to grow.",
    },
    Def {
        id: "goal-regional-city",
        name: "Regional City",
        description: "Reach 10,000 residents with 60% approval and services ahead.",
    },
];

const EXTRA_DEFS: [Def; 6] = [
    Def {
        id: "treasury-surplus",
        name: "Healthy Treasury",
        description: "Accumulate $250,000 or more in the city treasury.",
    },
    Def {
        id: "transit-pioneer",
        name: "Transit Pioneer",
        description: "Open at least one tram line.",
    },
    Def {
        id: "beloved-mayor",
        name: "Beloved Mayor",
        description: "Hold 80% approval with at least 1,000 residents.",
    },
    Def {
        id: "metropolis-25k",
        name: "Metropolis",
        description: "Grow a city to 25,000 residents.",
    },
    Def {
        id: "first-dilemma",
        name: "Hard Choices",
        description: "Resolve your first city hall dilemma.",
    },
    Def {
        id: "city-festival",
        name: "Civic Champion",
        description: "Launch a city-wide mayor's initiative.",
    },
];

fn all_defs() -> impl Iterator<Item = Def> {
    GOAL_DEFS.into_iter().chain(EXTRA_DEFS)
}

fn eval_mask(sim: &Sim) -> u32 {
    let mut mask = 0u32;
    for gv in sim.goals() {
        if gv.done {
            mask |= 1 << gv.goal.index();
        }
    }
    if sim.treasury >= 250_000 {
        mask |= 1 << 10;
    }
    if sim.trams_open() > 0 {
        mask |= 1 << 11;
    }
    if sim.population() >= 1_000 && sim.approval_pct() >= 80 {
        mask |= 1 << 12;
    }
    if sim.population() >= 25_000 {
        mask |= 1 << 13;
    }
    if sim.dilemmas_resolved() > 0 {
        mask |= 1 << 14;
    }
    if sim.campaigns_run() > 0 {
        mask |= 1 << 15;
    }
    mask
}

pub(crate) struct AchievementTracker {
    store_path: PathBuf,
    store: EarnedStore,
    last_mask: u32,
}

impl AchievementTracker {
    pub(crate) fn start() -> Self {
        let store_path = crate::saves::save_dir().join(STORE_FILE);
        let store = EarnedStore::load(&store_path);
        let tracker = Self {
            store_path,
            store,
            last_mask: 0,
        };
        let _ = export_snapshot_from_env(&tracker.snapshot());
        tracker
    }

    pub(crate) fn snapshot(&self) -> AchievementSnapshot {
        AchievementSnapshot::new(
            all_defs()
                .map(|d| AchievementEntry {
                    id: d.id.to_string(),
                    name: d.name.to_string(),
                    description: d.description.to_string(),
                    earned_at: self.store.earned_at(d.id).map(ToOwned::to_owned),
                })
                .collect(),
        )
    }

    /// Evaluate milestones in O(1); only writes disk on new unlocks or `force_export`.
    pub(crate) fn sync(&mut self, sim: &Sim, force_export: bool) {
        let mask = eval_mask(sim);
        if !force_export && mask == self.last_mask {
            return;
        }
        self.last_mask = mask;
        let now = now_utc_iso8601();
        let mut unlocked_any = false;
        for (idx, def) in all_defs().enumerate() {
            if mask & (1 << idx) != 0 && self.store.unlock(def.id, &now) {
                unlocked_any = true;
            }
        }
        if unlocked_any {
            let _ = self.store.save(&self.store_path);
        }
        if unlocked_any || force_export {
            let _ = export_snapshot_from_env(&self.snapshot());
        }
    }
}
