use crate::motion;
use winbattery_core::ipc::{RecordState, StatusSnapshot};

pub(super) fn health_values(status: &StatusSnapshot, now: u64) -> (Option<u32>, Option<u32>) {
    let health = status
        .health
        .as_ref()
        .filter(|health| health.is_current(now));
    (
        health
            .and_then(|health| health.percent())
            .map(|value| value.round() as u32),
        health
            .and_then(|health| health.cycles)
            .filter(|value| (1..u32::MAX).contains(value)),
    )
}

#[derive(Default)]
pub(super) struct HomeValues {
    battery: motion::Value,
    health: motion::Value,
    cycles: motion::Value,
    usage: Vec<((String, String), motion::Value, motion::Beat)>,
    routine: Vec<(String, motion::Value, motion::Beat)>,
}

pub(super) struct HomePresentation {
    pub(super) entrance: motion::Entrance,
    pub(super) battery: Option<f32>,
    pub(super) health: Option<f32>,
    pub(super) cycles: Option<f32>,
    pub(super) usage: Vec<f32>,
    pub(super) usage_progress: Vec<f32>,
    pub(super) routine: Vec<f32>,
}

impl HomeValues {
    pub(super) fn sample(
        &mut self,
        status: &StatusSnapshot,
        entrance: motion::Entrance,
    ) -> HomePresentation {
        let now = winbattery_core::now_ms();
        let (health, cycles) = health_values(status, now);
        let battery = status
            .state
            .as_ref()
            .filter(|state| state.percent_known && status.reading_is_current(now))
            .map(|state| f32::from(state.percent));
        self.usage.retain(|((name, path), _, _)| {
            status
                .app_usage
                .rows
                .iter()
                .any(|row| &row.name == name && &row.exe_path == path)
        });
        let (usage, usage_progress) = status
            .app_usage
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let key = (row.name.clone(), row.exe_path.clone());
                let position = self
                    .usage
                    .iter()
                    .position(|(id, _, _)| *id == key)
                    .unwrap_or_else(|| {
                        self.usage.push((
                            key,
                            motion::Value::default(),
                            motion::USAGE.stagger(index, 4, 50),
                        ));
                        self.usage.len() - 1
                    });
                let progress = entrance.fraction(self.usage[position].2);
                let value = self.usage[position]
                    .1
                    .sample(Some(row.share.clamp(0.0, 1.0)), progress)
                    .unwrap_or(0.0);
                (value, progress)
            })
            .unzip();
        let history = &status.history[status.history.len().saturating_sub(7)..];
        self.routine
            .retain(|(id, _, _)| history.iter().any(|day| &day.day == id));
        let routine = history
            .iter()
            .enumerate()
            .map(|(index, day)| {
                let position = self
                    .routine
                    .iter()
                    .position(|(id, _, _)| id == &day.day)
                    .unwrap_or_else(|| {
                        self.routine.push((
                            day.day.clone(),
                            motion::Value::default(),
                            motion::ROUTINE.stagger(index, 6, 45),
                        ));
                        self.routine.len() - 1
                    });
                let target = (status.record.state == RecordState::Sealed && day.samples > 0)
                    .then(|| f32::from(day.max.min(100)));
                let progress = entrance.fraction(self.routine[position].2);
                self.routine[position]
                    .1
                    .sample(target, progress)
                    .unwrap_or(0.0)
            })
            .collect();
        HomePresentation {
            entrance,
            battery: self
                .battery
                .sample(battery, entrance.fraction(motion::BATTERY)),
            health: self.health.sample(
                health.map(|value| value as f32),
                entrance.fraction(motion::HEALTH),
            ),
            cycles: self.cycles.sample(
                cycles.map(|value| value as f32),
                entrance.fraction(motion::HEALTH),
            ),
            usage,
            usage_progress,
            routine,
        }
    }
}
