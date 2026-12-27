//! For each group of the process's threads: the processor time it had, and
//! the time its threads were ready with no processor.
//!
//! A frame that waits for threads that wait for a processor is long by that
//! wait, and the process's processor time does not show it: a thread that
//! is ready and does not run costs nothing there. The host's list of the
//! process's threads has both figures: the processor time of each thread so
//! far, and its state in the scheduler at the moment of the look.
//!
//! `SIMONE_THREAD_STATS=1|<seconds>` (off unless asked; `1` is a line a
//! minute, a number from 5 to 600 the seconds between lines): a thread of
//! ours looks at the list every [`LOOK_EVERY`] and sums by group
//! (`crate::threadgroups`). A line of the log has, for each group,
//! `threads/cpu/run/ready/share`:
//! - `threads`: the threads of the group (the mean over the looks);
//! - `cpu`: the processor time of the group, in processors (the host's
//!   thread times, which no look of ours takes part in);
//! - `run`: the threads on a processor at a look (the mean);
//! - `ready`: the threads ready with no processor at a look (the mean);
//! - `share`: `ready / (run + ready)`, the part of the time the group's
//!   threads could run in which they had no processor.
//!
//! `all` is the same over every thread of the process. With an alternation
//! (`crate::threadprio`) the stretches with and without what alternates
//! have a line each (`alt=1`, `alt=0`), so that one run compares the two.
//!
//! What the figures are not: the looking thread runs at the highest
//! priority, so that a full machine does not choose the moments of its
//! looks, and at each look it has a processor. With the processor split
//! that is a service processor. Without it, it is one of the title's, and
//! one thread that would run there is counted as ready: `ready` is up to
//! one thread too high over all groups, the same in both stretches of an
//! alternation. The processor time between two looks counts for the
//! stretch of the second one.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::threadgroups::{GROUPS, Group, Look, Noted};

/// The seconds between two lines with `SIMONE_THREAD_STATS=1`.
const A_MINUTE: u64 = 60;

/// The time between two looks.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// What `SIMONE_THREAD_STATS` asks for: nothing (unset, empty, `0`, `off`),
/// the seconds between two lines (`1` and `on`: a minute; else 5 to 600),
/// or the text that is none.
fn asked(value: Option<&str>) -> Result<Option<u64>, String> {
    let Some(text) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    match text.to_ascii_lowercase().as_str() {
        "0" | "off" => Ok(None),
        "1" | "on" => Ok(Some(A_MINUTE)),
        number => match number.parse::<u64>() {
            Ok(seconds) if (5..=600).contains(&seconds) => Ok(Some(seconds)),
            _ => Err(text.to_owned()),
        },
    }
}

/// The seconds between two lines (`SIMONE_THREAD_STATS`), read once; none:
/// no sums.
fn period() -> Option<u64> {
    static PERIOD: OnceLock<Option<u64>> = OnceLock::new();
    *PERIOD.get_or_init(|| {
        let value = std::env::var("SIMONE_THREAD_STATS").ok();
        asked(value.as_deref()).unwrap_or_else(|text| {
            tracing::warn!(
                value = text,
                "SIMONE_THREAD_STATS: none of off, 1 and a number of seconds from 5 to 600; no \
                 sums"
            );
            None
        })
    })
}

/// Whether the threads are summed by group (`SIMONE_THREAD_STATS`).
pub(crate) fn on() -> bool {
    period().is_some()
}

/// The sums of the looks of one stretch kind since the last line.
#[derive(Clone, Debug, Default, PartialEq)]
struct Sums {
    /// The looks.
    looks: u64,
    /// The time the looks cover, in ns.
    nanos: u64,
    /// For each group, over the looks: its threads, the processor time
    /// they had since the look before (in 100 ns), those on a processor,
    /// and those ready with no processor.
    threads: [u64; GROUPS],
    time: [u64; GROUPS],
    run: [u64; GROUPS],
    ready: [u64; GROUPS],
}

/// A thread at the look before: when it was created, the number of the
/// note it had (0: none), its processor time, and the look's number.
#[derive(Clone, Copy, Debug)]
struct Seen {
    created: i64,
    seq: u32,
    time: u64,
    look: u64,
}

/// Whether the note with the number `seq` is that of a thread that ended:
/// the thread with its id was seen `before` (created then, with that note's
/// number), and the thread with the id now was `created` at another time
/// and nobody noted it since.
fn stale(before: Option<(i64, u32)>, created: i64, seq: u32) -> bool {
    before.is_some_and(|(was_created, was_seq)| was_created != created && was_seq == seq)
}

/// Adds the look number `look` at the process's `threads` to `sums`: it
/// covers `nanos`, `noted` are the threads with a group, `seen` what the
/// look before saw, and `own` is the looking thread, whose state is not
/// counted (it runs at every look). Returns the notes of threads that
/// ended, for the caller to drop.
fn count(
    sums: &mut Sums,
    seen: &mut HashMap<u32, Seen>,
    threads: &[Look],
    noted: &[Noted],
    own: u32,
    look: u64,
    nanos: u64,
) -> Vec<Noted> {
    let mut ended = Vec::new();
    sums.looks += 1;
    sums.nanos += nanos;
    for thread in threads {
        let before = seen.get(&thread.id).copied();
        let mut note = noted.iter().find(|note| note.id == thread.id).copied();
        if let Some(found) = note {
            let was = before.map(|before| (before.created, before.seq));
            if stale(was, thread.created, found.seq) {
                ended.push(found);
                note = None;
            }
        }
        let group = note.map_or(Group::Other, |note| note.group) as usize;
        sums.threads[group] += 1;
        if let Some(before) = before.filter(|before| before.created == thread.created) {
            sums.time[group] += thread.time.saturating_sub(before.time);
        }
        if thread.id != own {
            match crate::threadgroups::runs(thread.state) {
                Some(true) => sums.run[group] += 1,
                Some(false) => sums.ready[group] += 1,
                None => {}
            }
        }
        seen.insert(
            thread.id,
            Seen {
                created: thread.created,
                seq: note.map_or(0, |note| note.seq),
                time: thread.time,
                look,
            },
        );
    }
    // (A thread that is not in this look has ended.)
    seen.retain(|_, thread| thread.look == look);
    ended
}

/// One group's part of a line: `name=threads/cpu/run/ready/share` (the
/// module's text), from its sums over `looks` looks that cover `seconds`.
fn part(name: &str, sums: [u64; 4], looks: u64, seconds: f64) -> String {
    let [threads, time, run, ready] = sums;
    let mean = |n: u64| n as f64 / looks.max(1) as f64;
    let cpu = if seconds > 0.0 {
        time as f64 / 1e7 / seconds
    } else {
        0.0
    };
    let able = run + ready;
    let share = if able == 0 {
        0.0
    } else {
        ready as f64 / able as f64
    };
    format!(
        " {name}={:.0}/{cpu:.2}/{:.2}/{:.2}/{share:.2}",
        mean(threads),
        mean(run),
        mean(ready)
    )
}

/// The line of the stretches of one kind (`arm`: with what alternates,
/// without it, or none when nothing alternates) of the time `label` names.
/// Fixed keys in a fixed order, so that a script reads it by key.
fn line(label: &str, arm: Option<bool>, sums: &Sums) -> String {
    let seconds = sums.nanos as f64 / 1e9;
    let alt = match arm {
        None => "-",
        Some(true) => "1",
        Some(false) => "0",
    };
    let mut text = format!(
        "threads, {label}: alt={alt} looks={} seconds={seconds:.1}",
        sums.looks
    );
    let of = |group: usize| {
        [
            sums.threads[group],
            sums.time[group],
            sums.run[group],
            sums.ready[group],
        ]
    };
    let mut all = [0u64; 4];
    for group in Group::ALL {
        let sums = of(group as usize);
        for (sum, n) in all.iter_mut().zip(sums) {
            *sum += n;
        }
    }
    text.push_str(&part("all", all, sums.looks, seconds));
    for group in Group::ALL {
        text.push_str(&part(group.name(), of(group as usize), sums.looks, seconds));
    }
    text
}

/// What a line says of the time it covers.
fn label(seconds: u64) -> String {
    if seconds == A_MINUTE {
        "last minute".to_owned()
    } else {
        format!("last {seconds} s")
    }
}

/// The looking thread: a look every [`LOOK_EVERY`], a line for each kind of
/// stretch every `seconds`.
fn run(seconds: u64) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    /// The looks in a row with no answer of the host after which the thread
    /// gives up.
    const UNTOLD_MOST: u32 = 50;
    crate::threadgroups::enter_tool();
    // SAFETY: this thread's own pseudo handle, and no arguments.
    let own = unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        GetCurrentThreadId()
    };
    let (label, every) = (label(seconds), Duration::from_secs(seconds));
    let arms = [None, Some(true), Some(false)];
    let mut sums: [Sums; 3] = Default::default();
    let (mut buffer, mut seen) = (Vec::new(), HashMap::new());
    let (mut look, mut untold) = (0u64, 0u32);
    let mut last = Instant::now();
    let mut written = last;
    loop {
        std::thread::sleep(LOOK_EVERY);
        let threads = crate::threadgroups::look(&mut buffer);
        let now = Instant::now();
        if threads.is_empty() {
            untold += 1;
            if untold >= UNTOLD_MOST {
                tracing::warn!(
                    "SIMONE_THREAD_STATS: the host does not list the process's threads; no sums"
                );
                return;
            }
            last = now;
            continue;
        }
        untold = 0;
        look += 1;
        let arm = crate::threadprio::arm();
        let at = arms.iter().position(|&a| a == arm).unwrap_or(0);
        let noted = crate::threadgroups::noted();
        let nanos = now.duration_since(last).as_nanos() as u64;
        for note in count(&mut sums[at], &mut seen, &threads, &noted, own, look, nanos) {
            crate::threadgroups::forget(note.id, note.seq);
        }
        last = now;
        if now.duration_since(written) < every {
            continue;
        }
        written = now;
        for (sums, arm) in sums.iter_mut().zip(arms) {
            let sums = std::mem::take(sums);
            if sums.looks != 0 {
                tracing::info!("{}", line(&label, arm, &sums));
            }
        }
    }
}

/// Starts the looking thread (`SIMONE_THREAD_STATS`); nothing without the
/// switch. Called once (`crate::threadgroups::start`).
pub(crate) fn start() {
    let Some(seconds) = period() else {
        return;
    };
    tracing::info!(
        seconds,
        "thread sums: a line for each group of threads, with its processor time and the time it \
         was ready with no processor (SIMONE_THREAD_STATS; keys: threads/cpu/run/ready/share)"
    );
    if let Err(e) = std::thread::Builder::new()
        .name("simone-thread-stats".into())
        .spawn(move || run(seconds))
    {
        tracing::warn!(error = %e, "SIMONE_THREAD_STATS: no thread for the sums");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_names_the_seconds_between_lines_or_nothing_or_is_refused() {
        for none in [None, Some(""), Some("  "), Some("0"), Some(" Off ")] {
            assert_eq!(asked(none), Ok(None), "{none:?}");
        }
        assert_eq!(asked(Some("1")), Ok(Some(60)));
        assert_eq!(asked(Some("on")), Ok(Some(60)));
        assert_eq!(asked(Some(" 10 ")), Ok(Some(10)));
        assert_eq!(asked(Some("5")), Ok(Some(5)));
        assert_eq!(asked(Some("600")), Ok(Some(600)));
        for bad in ["2", "4", "601", "-5", "2.5", "often"] {
            assert_eq!(asked(Some(bad)), Err(bad.to_owned()), "{bad}");
        }
        assert_eq!(label(60), "last minute");
        assert_eq!(label(10), "last 10 s");
    }

    #[test]
    fn a_note_is_stale_when_another_thread_has_the_id_and_nobody_noted_it() {
        // The first sight of a thread: its note is its own.
        assert!(!stale(None, 50, 3));
        // The same thread as before.
        assert!(!stale(Some((50, 3)), 50, 3));
        // Another thread has the id, and the note is the old one.
        assert!(stale(Some((50, 3)), 90, 3));
        // Another thread has the id, and it was noted as it started.
        assert!(!stale(Some((50, 3)), 90, 4));
    }

    fn thread(id: u32, created: i64, time: u64, state: u32) -> Look {
        Look {
            id,
            created,
            time,
            state,
        }
    }

    fn note(id: u32, group: Group, seq: u32) -> Noted {
        Noted { id, group, seq }
    }

    #[test]
    fn a_look_sums_the_threads_by_group() {
        let (record, replay, other) = (
            Group::Record as usize,
            Group::Replay as usize,
            Group::Other as usize,
        );
        let noted = [
            note(10, Group::Record, 1),
            note(11, Group::Record, 2),
            note(20, Group::Replay, 3),
            note(99, Group::Service, 4),
        ];
        let (mut sums, mut seen) = (Sums::default(), HashMap::new());
        // The first look: one record thread runs, one is ready, the replay
        // thread waits, a thread of nobody is ready, and the looking thread
        // (99) runs, which is not counted.
        let first = [
            thread(10, 1, 1_000, 2),
            thread(11, 1, 2_000, 1),
            thread(20, 1, 500, 5),
            thread(30, 1, 0, 7),
            thread(99, 1, 40, 2),
        ];
        assert!(count(&mut sums, &mut seen, &first, &noted, 99, 1, 100).is_empty());
        assert_eq!((sums.looks, sums.nanos), (1, 100));
        assert_eq!(sums.threads[record], 2);
        assert_eq!((sums.run[record], sums.ready[record]), (1, 1));
        assert_eq!((sums.run[replay], sums.ready[replay]), (0, 0));
        assert_eq!((sums.run[other], sums.ready[other]), (0, 1));
        let service = Group::Service as usize;
        assert_eq!((sums.threads[service], sums.run[service]), (1, 0));
        // No processor time yet: a thread's first look has nothing before.
        assert_eq!(sums.time, [0; GROUPS]);
        // The second look: the record threads had 300 and 0 more, the replay
        // thread 250; thread 30 ended.
        let second = [
            thread(10, 1, 1_300, 3),
            thread(11, 1, 2_000, 5),
            thread(20, 1, 750, 2),
            thread(99, 1, 60, 2),
        ];
        assert!(count(&mut sums, &mut seen, &second, &noted, 99, 2, 100).is_empty());
        assert_eq!(sums.time[record], 300);
        assert_eq!(sums.time[replay], 250);
        assert_eq!(sums.time[service], 20);
        assert_eq!((sums.run[record], sums.ready[record]), (1, 2));
        assert_eq!(sums.run[replay], 1);
        assert_eq!(sums.threads[record], 4);
        assert_eq!(sums.threads[other], 1);
        assert!(!seen.contains_key(&30));
    }

    #[test]
    fn a_thread_with_the_id_of_an_ended_one_is_not_of_its_group() {
        let noted = [note(10, Group::Record, 1)];
        let (mut sums, mut seen) = (Sums::default(), HashMap::new());
        let (record, other) = (Group::Record as usize, Group::Other as usize);
        assert!(
            count(
                &mut sums,
                &mut seen,
                &[thread(10, 1, 100, 2)],
                &noted,
                0,
                1,
                1
            )
            .is_empty()
        );
        // The record thread ended; a thread of the host has its id now.
        let ended = count(
            &mut sums,
            &mut seen,
            &[thread(10, 7, 900, 2)],
            &noted,
            0,
            2,
            1,
        );
        assert_eq!(ended, vec![note(10, Group::Record, 1)]);
        assert_eq!((sums.run[record], sums.run[other]), (1, 1));
        // Its processor time is not the ended thread's: nothing is added.
        assert_eq!(sums.time, [0; GROUPS]);
        // The note is gone (the caller dropped it): the next look counts on.
        assert!(count(&mut sums, &mut seen, &[thread(10, 7, 950, 2)], &[], 0, 3, 1).is_empty());
        assert_eq!(sums.time[other], 50);
        // A thread noted as it started, with the id of an ended one, keeps
        // its note.
        let noted = [note(10, Group::Title, 2)];
        let ended = count(
            &mut sums,
            &mut seen,
            &[thread(10, 9, 0, 5)],
            &noted,
            0,
            4,
            1,
        );
        assert!(ended.is_empty());
        assert_eq!(sums.threads[Group::Title as usize], 1);
    }

    #[test]
    fn a_line_has_every_group_by_key() {
        let mut sums = Sums {
            looks: 100,
            nanos: 10_000_000_000,
            ..Sums::default()
        };
        let record = Group::Record as usize;
        // Eight record threads; 11.8 s of processor time in 10 s; 1.16 on a
        // processor and 2.45 ready at a look.
        sums.threads[record] = 800;
        sums.time[record] = 118_000_000;
        sums.run[record] = 116;
        sums.ready[record] = 245;
        let replay = Group::Replay as usize;
        sums.threads[replay] = 600;
        sums.time[replay] = 15_000_000;
        sums.run[replay] = 150;
        let text = line("last 10 s", Some(true), &sums);
        assert!(
            text.starts_with(
                "threads, last 10 s: alt=1 looks=100 seconds=10.0 all=14/1.33/2.66/2.45/0.48 \
                 record=8/1.18/1.16/2.45/0.68 submit=0/0.00/0.00/0.00/0.00 "
            ),
            "{text}"
        );
        assert!(text.contains(" replay=6/0.15/1.50/0.00/0.00 "), "{text}");
        assert!(text.ends_with(" other=0/0.00/0.00/0.00/0.00"), "{text}");
        for group in Group::ALL {
            assert!(text.contains(&format!(" {}=", group.name())), "{text}");
        }
        // No alternation, and a period with no looks: no division by zero.
        let text = line("last minute", None, &Sums::default());
        assert!(
            text.starts_with("threads, last minute: alt=- looks=0 seconds=0.0 all=0/0.00/"),
            "{text}"
        );
        assert_eq!(
            line("x", Some(false), &Sums::default()).split(' ').nth(2),
            Some("alt=0")
        );
    }
}
