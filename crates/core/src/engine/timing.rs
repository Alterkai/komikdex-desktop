//! The actor's side of when chapters appear (see [`crate::schedule`]).

use std::collections::HashMap;

use crate::engine::actor::Actor;
use crate::engine::model::{DraftItem, parse_number};
use crate::engine::{ChapterId, SiteId};
use crate::schedule::{Plan, Publish};

type SeriesKey = (String, Vec<(SiteId, Option<String>)>);

/// Chapters that share a plan: those the window lists under one heading.
fn series_key(draft: &DraftItem) -> SeriesKey {
    let to = draft.targets.iter();
    let mangas = to.map(|to| (to.site, to.manga.as_ref().map(|m| m.id.clone())));
    (draft.series.trim().to_string(), mangas.collect())
}

impl Actor {
    /// Whether the computer has to stay awake.
    pub fn working(&self) -> bool {
        let uploading = self.running.is_some() || self.sites.iter().any(|s| s.reconnect.is_some());
        !self.stopping && (uploading || self.library_busy())
    }

    /// Chapters that join a series, such as folders added later, follow its plan.
    /// Between "now" and anything else "now" loses, as it cannot be undone.
    pub fn share_plans(&mut self) {
        if self.drafts.iter().all(|d| d.plan == Plan::Now) {
            return;
        }
        let mut plans = HashMap::new();
        for draft in self.drafts.iter().filter(|d| d.plan != Plan::Now) {
            plans.entry(series_key(draft)).or_insert(draft.plan);
        }
        for draft in &mut self.drafts {
            if let Some(&plan) = plans.get(&series_key(draft)) {
                draft.plan = plan;
            }
        }
    }

    /// The drafts of every scheduled series that take a place in it, by number.
    fn in_order(&self) -> Vec<Vec<usize>> {
        let mut series: HashMap<_, Vec<(f64, usize)>> = HashMap::new();
        for (index, draft) in self.drafts.iter().enumerate() {
            let known = draft.targets.iter().all(|to| {
                let target = draft.target(to);
                target.is_some_and(|target| self.already_exists(&target))
            });
            if !matches!(draft.plan, Plan::Schedule(_))
                || draft.no_pages
                || draft.unreadable
                || known
            {
                continue;
            }
            if let Some(number) = parse_number(&draft.number) {
                let members = series.entry(series_key(draft)).or_default();
                members.push((number, index));
            }
        }
        series
            .into_values()
            .map(|mut members| {
                members.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                members.into_iter().map(|(_, index)| index).collect()
            })
            .collect()
    }

    /// What the plan means for every draft, in draft order.
    pub fn publish_times(&self) -> Vec<Option<Publish>> {
        let mut times: Vec<Option<Publish>> = self
            .drafts
            .iter()
            .map(|draft| match draft.plan {
                Plan::Now => Some(Publish::Now),
                Plan::Draft => Some(Publish::Draft),
                Plan::Schedule(_) => draft.own_time.map(Publish::At),
            })
            .collect();
        for members in self.in_order() {
            for (nth, index) in members.into_iter().enumerate() {
                let draft = &self.drafts[index];
                // One with its own time keeps its place, so the others stay put.
                if let (Plan::Schedule(schedule), None) = (draft.plan, draft.own_time) {
                    times[index] = Some(Publish::At(schedule.at(nth, self.zone)));
                }
            }
        }
        times
    }

    /// Before `leaving` go into the queue: the drafts that stay behind keep the
    /// times they had, and later ones go on from there.
    pub fn keep_times_without(
        &mut self,
        leaving: &[ChapterId],
        times: &HashMap<ChapterId, Publish>,
    ) {
        for members in self.in_order() {
            let gone = |index: &&usize| leaving.contains(&self.drafts[**index].id);
            let count = members.iter().filter(gone).count();
            if count == 0 {
                continue;
            }
            let staying: Vec<usize> = members.iter().filter(|i| !gone(i)).copied().collect();
            let Some(&one) = staying.first() else {
                continue;
            };
            let Plan::Schedule(schedule) = self.drafts[one].plan else {
                continue;
            };
            let rest = schedule.after(count, self.zone);
            for (nth, index) in staying.into_iter().enumerate() {
                let draft = &mut self.drafts[index];
                if draft.own_time.is_none()
                    && let Some(&Publish::At(at)) = times.get(&draft.id)
                    && rest.at(nth, self.zone) != at
                {
                    draft.own_time = Some(at);
                }
            }
            // Also those without a place in it yet.
            let key = series_key(&self.drafts[one]);
            for draft in self.drafts.iter_mut().filter(|d| series_key(d) == key) {
                draft.plan = Plan::Schedule(rest);
            }
        }
    }
}
