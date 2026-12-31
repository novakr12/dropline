use super::{NodeEvent, SharedState};
use crate::notify::send_notification;
use crate::progress_note::ProgressNotes;
use crate::{TransferDirection, TransferProgress};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;

// Photo backups arrive as many separate transfers, so we group them per peer and close out
// the summary notification after BACKUP_IDLE of quiet (or mark stalled after BACKUP_STALLED).
const REFRESH: Duration = Duration::from_secs(1);
const BACKUP_IDLE: Duration = Duration::from_secs(60);
const BACKUP_STALLED: Duration = Duration::from_secs(600);

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    title: String,
    body: String,
}

struct Job {
    started: Instant,
    last_seen: Instant,
    receiving: bool,
    peer_name: String,
    title: String,
    body: String,
    percent: Option<u8>,
    file: String,
    backup: Option<Backup>,
    note: Option<u32>,
    dismissed: bool,
}

struct Backup {
    saved: usize,
    last: TransferProgress,
}

impl Backup {
    fn stopped(self) -> Option<TransferProgress> {
        let TransferProgress {
            files_done,
            files_total,
            ..
        } = self.last;
        (!self.last.is_over()).then(|| TransferProgress {
            finished: true,
            error: Some(format!(
                "stopped after {files_done} of {files_total} photos"
            )),
            ..self.last
        })
    }
}

struct EndedBackup {
    note: Option<u32>,
    outcome: Option<Outcome>,
    stopped: Option<TransferProgress>,
}

#[derive(Default)]
struct Jobs(HashMap<String, Job>);

impl Jobs {
    fn update(
        &mut self,
        now: Instant,
        progress: TransferProgress,
    ) -> (Option<u32>, Option<Outcome>) {
        let peer = progress.peer_name.clone();
        let key = if progress.backup {
            format!("backup {peer}")
        } else {
            progress.transfer_id.clone()
        };
        if progress.backup && progress.error.is_some() && !self.0.contains_key(&key) {
            return (None, None);
        }
        let job = self.0.entry(key.clone()).or_insert_with(|| Job {
            started: now,
            last_seen: now,
            receiving: true,
            peer_name: peer.clone(),
            title: match (progress.backup, progress.direction) {
                (true, _) => format!("Backing up photos from {peer}"),
                (_, TransferDirection::Send) => format!("Sending to {peer}"),
                (_, TransferDirection::Receive) => format!("Receiving from {peer}"),
            },
            body: String::new(),
            percent: None,
            file: String::new(),
            backup: progress.backup.then(|| Backup {
                saved: 0,
                last: progress.clone(),
            }),
            note: None,
            dismissed: false,
        });
        job.last_seen = now;
        job.receiving = !progress.finished;
        if progress.bytes_total > 0 && !progress.current_file.is_empty() {
            job.file = progress.current_file.clone();
        }
        if progress.backup && progress.files_total > 1 {
            job.describe(&progress);
        }
        if let Some(backup) = &mut job.backup {
            backup.saved += usize::from(progress.finished && progress.error.is_none());
            if progress.files_total <= 1 {
                job.body = format!("{} saved so far", backup.saved);
            }
            backup.last = progress;
            return (None, None);
        }
        if !progress.finished {
            job.describe(&progress);
            return (None, None);
        }
        let note = job.note;
        let outcome = job.outcome(&progress);
        self.0.remove(&key);
        (note, outcome)
    }

    fn finished_backups(&mut self, now: Instant) -> Vec<EndedBackup> {
        self.0
            .extract_if(|_, job| job.backup_ended(now))
            .filter_map(|(_, job)| {
                let backup = job.backup?;
                let outcome = (backup.saved > 0).then(|| Outcome {
                    title: format!("Photo backup from {}", job.peer_name),
                    body: match backup.saved {
                        1 => "1 photo or video saved".to_string(),
                        count => format!("{count} photos and videos saved"),
                    },
                });
                Some(EndedBackup {
                    note: job.note,
                    outcome,
                    stopped: backup.stopped(),
                })
            })
            .collect()
    }

    fn visible(&mut self, now: Instant) -> impl Iterator<Item = &mut Job> {
        self.0
            .values_mut()
            .filter(move |job| !job.dismissed && now.duration_since(job.started) >= REFRESH)
    }

    fn dismiss(&mut self, note: u32) {
        for job in self.0.values_mut().filter(|job| job.note == Some(note)) {
            job.dismissed = true;
            job.note = None;
        }
    }
}

impl Job {
    fn backup_ended(&self, now: Instant) -> bool {
        let Some(backup) = &self.backup else {
            return false;
        };
        let limit = if self.receiving {
            BACKUP_STALLED
        } else if backup.last.files_total > 1
            && backup.last.is_over()
            && backup.last.error.is_none()
        {
            Duration::ZERO
        } else {
            BACKUP_IDLE
        };
        now.duration_since(self.last_seen) >= limit
    }

    fn describe(&mut self, progress: &TransferProgress) {
        if progress.finished {
            return;
        }
        if progress.bytes_total == 0 {
            self.body.clone_from(&progress.current_file);
            return;
        }
        let percent = (progress.fraction() * 100.0) as u8;
        self.percent = Some(percent);
        self.body = format!("{} · {percent}%", progress.file_label());
    }

    fn outcome(&self, progress: &TransferProgress) -> Option<Outcome> {
        let peer = &self.peer_name;
        match (&progress.error, progress.direction) {
            (Some(err), TransferDirection::Send) => Some(Outcome {
                title: format!("Couldn't send to {peer}"),
                body: err.clone(),
            }),
            (Some(err), TransferDirection::Receive) => Some(Outcome {
                title: format!("Couldn't receive from {peer}"),
                body: err.clone(),
            }),
            (None, TransferDirection::Send) => Some(Outcome {
                title: format!("Sent to {peer}"),
                body: match progress.files_total {
                    1 if !self.file.is_empty() => self.file.clone(),
                    1 => "1 file".to_string(),
                    count => format!("{count} files"),
                },
            }),
            (None, TransferDirection::Receive) => None,
        }
    }
}

pub(crate) async fn run_progress_notes(state: Arc<SharedState>, mut stop: watch::Receiver<bool>) {
    let mut events = state.events.subscribe();
    let mut notes = ProgressNotes::connect().await;
    let mut jobs = Jobs::default();
    let mut refresh = tokio::time::interval(REFRESH);
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            () = async { drop(stop.wait_for(|stopped| *stopped).await) } => break,
            event = events.recv() => match event {
                Ok(NodeEvent::TransferUpdated(progress)) => {
                    let (note, outcome) = jobs.update(Instant::now(), progress);
                    finish(&state, &notes, note, outcome).await;
                }
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => close_all(&notes, &mut jobs).await,
                Err(RecvError::Closed) => break,
            },
            note = notes.dismissed() => jobs.dismiss(note),
            _ = refresh.tick(), if !jobs.0.is_empty() => {
                let now = Instant::now();
                for ended in jobs.finished_backups(now) {
                    finish(&state, &notes, ended.note, ended.outcome).await;
                    if let Some(stopped) = ended.stopped {
                        state.emit(NodeEvent::TransferUpdated(stopped));
                    }
                }
                if state.config.read().await.notifications {
                    for job in jobs.visible(now) {
                        let shown = notes.show(job.note, &job.title, &job.body, job.percent).await;
                        job.note = shown.or(job.note);
                        job.dismissed = job.note.is_none();
                    }
                } else {
                    close_notes(&notes, &mut jobs).await;
                }
            }
        }
    }
    close_all(&notes, &mut jobs).await;
}

async fn finish(
    state: &SharedState,
    notes: &ProgressNotes,
    note: Option<u32>,
    outcome: Option<Outcome>,
) {
    if let Some(note) = note {
        notes.close(note).await;
    }
    if let Some(outcome) = outcome
        && state.config.read().await.notifications
    {
        send_notification(&outcome.title, &outcome.body);
    }
}

async fn close_notes(notes: &ProgressNotes, jobs: &mut Jobs) {
    for job in jobs.0.values_mut() {
        if let Some(note) = job.note.take() {
            notes.close(note).await;
        }
    }
}

async fn close_all(notes: &ProgressNotes, jobs: &mut Jobs) {
    close_notes(notes, jobs).await;
    jobs.0.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(id: &str, direction: TransferDirection) -> TransferProgress {
        TransferProgress {
            transfer_id: id.to_string(),
            peer_name: "Pixel".to_string(),
            direction,
            current_file: "a.jpg".to_string(),
            files_done: 0,
            files_total: 1,
            bytes_done: 45,
            bytes_total: 100,
            file_bytes_done: 45,
            file_bytes_total: 100,
            finished: false,
            error: None,
            saved: Vec::new(),
            backup: false,
        }
    }

    fn shown(jobs: &mut Jobs, now: Instant) -> Vec<(String, String)> {
        jobs.visible(now)
            .map(|job| (job.title.clone(), job.body.clone()))
            .collect()
    }

    fn text(title: &str, body: &str) -> (String, String) {
        (title.to_string(), body.to_string())
    }

    #[test]
    fn long_transfers_show_progress_until_they_finish() {
        let (mut jobs, start) = (Jobs::default(), Instant::now());
        let sending = progress("1", TransferDirection::Send);
        jobs.update(start, sending.clone());
        assert!(shown(&mut jobs, start).is_empty());

        let later = start + REFRESH;
        assert_eq!(
            shown(&mut jobs, later),
            [text("Sending to Pixel", "a.jpg · 45%")]
        );
        jobs.visible(later).for_each(|job| job.note = Some(9));

        let finished = TransferProgress {
            current_file: String::new(),
            finished: true,
            ..sending
        };
        let (note, outcome) = jobs.update(later, finished);
        let outcome = outcome.unwrap();
        assert_eq!(note, Some(9));
        assert_eq!(
            (outcome.title, outcome.body),
            text("Sent to Pixel", "a.jpg")
        );
        assert!(jobs.0.is_empty());
    }

    #[test]
    fn received_files_are_announced_elsewhere_but_failures_here() {
        let (mut jobs, now) = (Jobs::default(), Instant::now());
        let received = TransferProgress {
            finished: true,
            ..progress("1", TransferDirection::Receive)
        };
        assert_eq!(jobs.update(now, received.clone()), (None, None));

        let failed = TransferProgress {
            error: Some("no space left".to_string()),
            ..received
        };
        let outcome = jobs.update(now, failed).1.unwrap();
        assert_eq!(
            (outcome.title, outcome.body),
            text("Couldn't receive from Pixel", "no space left")
        );
    }

    #[test]
    fn a_backup_is_one_job_with_one_summary() {
        let (mut jobs, start) = (Jobs::default(), Instant::now());
        for id in ["1", "2", "3"] {
            let photo = TransferProgress {
                backup: true,
                finished: true,
                ..progress(id, TransferDirection::Receive)
            };
            assert_eq!(jobs.update(start, photo), (None, None));
        }
        assert_eq!(
            shown(&mut jobs, start + REFRESH),
            [text("Backing up photos from Pixel", "3 saved so far")]
        );
        assert!(jobs.finished_backups(start + REFRESH).is_empty());

        let video = TransferProgress {
            backup: true,
            ..progress("4", TransferDirection::Receive)
        };
        jobs.update(start, video.clone());
        assert!(jobs.finished_backups(start + BACKUP_IDLE).is_empty());
        jobs.update(
            start,
            TransferProgress {
                finished: true,
                ..video
            },
        );

        let ended = jobs.finished_backups(start + BACKUP_IDLE);
        let outcome = ended[0].outcome.as_ref().unwrap();
        assert_eq!(outcome.body, "4 photos and videos saved");
        assert!(jobs.0.is_empty());
    }

    #[test]
    fn an_empty_file_is_not_called_preparing() {
        let (mut jobs, now) = (Jobs::default(), Instant::now());
        let preparing = TransferProgress {
            current_file: "Preparing…".to_string(),
            bytes_total: 0,
            ..progress("1", TransferDirection::Send)
        };
        jobs.update(now, preparing.clone());
        let finished = TransferProgress {
            current_file: String::new(),
            finished: true,
            ..preparing
        };
        assert_eq!(jobs.update(now, finished).1.unwrap().body, "1 file");
    }

    #[test]
    fn a_dismissed_note_stays_away() {
        let (mut jobs, start) = (Jobs::default(), Instant::now());
        let receiving = progress("1", TransferDirection::Receive);
        jobs.update(start, receiving.clone());
        jobs.visible(start + REFRESH)
            .for_each(|job| job.note = Some(4));
        jobs.dismiss(4);
        jobs.update(start + REFRESH, receiving);
        assert!(shown(&mut jobs, start + REFRESH * 2).is_empty());
    }

    fn photo(number: usize, finished: bool) -> TransferProgress {
        TransferProgress {
            backup: true,
            current_file: "Photos/Pixel/2026-12/a.jpg".to_string(),
            files_done: if finished { number } else { number - 1 },
            files_total: 4,
            finished,
            ..progress("1", TransferDirection::Receive)
        }
    }

    #[test]
    fn a_counted_backup_shows_the_whole_and_ends_right_after_the_last_photo() {
        let (mut jobs, start) = (Jobs::default(), Instant::now());
        for number in 1..=3 {
            jobs.update(start, photo(number, true));
        }
        jobs.update(start, photo(4, false));
        let title = "Backing up photos from Pixel";
        assert_eq!(
            shown(&mut jobs, start + REFRESH),
            [text(title, "(4/4) a.jpg · 86%")]
        );
        assert!(jobs.finished_backups(start + BACKUP_IDLE).is_empty());

        jobs.update(start, photo(4, true));
        let ended = jobs.finished_backups(start);
        assert_eq!(
            ended[0].outcome.as_ref().unwrap().body,
            "4 photos and videos saved"
        );
        assert_eq!(ended[0].stopped, None);
    }

    #[test]
    fn a_backup_that_goes_quiet_is_reported_as_stopped_once() {
        let (mut jobs, start) = (Jobs::default(), Instant::now());
        jobs.update(start, photo(1, true));
        assert!(jobs.finished_backups(start + REFRESH).is_empty());

        let stopped = jobs.finished_backups(start + BACKUP_IDLE)[0]
            .stopped
            .clone()
            .unwrap();
        assert!(stopped.is_over());
        assert_eq!(
            stopped.error.as_deref(),
            Some("stopped after 1 of 4 photos")
        );
        jobs.update(start + BACKUP_IDLE, stopped);
        assert!(jobs.0.is_empty());
    }
}
