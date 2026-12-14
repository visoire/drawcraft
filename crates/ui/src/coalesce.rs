//! Full-rate pen and finger positions.
//!
//! A browser delivers at most one move event per frame and keeps the positions in between in
//! `PointerEvent.getCoalescedEvents()`. The toolkit only sees the delivered one, so a 240 Hz
//! stylus on a 60 Hz screen would lose three of four points: corners are cut, and the stroke
//! smoothing (which counts samples) flattens fast handwriting. The host reports the bundled
//! positions and [`expand_coalesced_moves`] puts them back into the input stream.

use egui::{Event, Pos2, TouchPhase};

/// The positions the browser bundled into one pointer move, in canvas CSS pixels, oldest first.
/// The last one is the position of the move event that was delivered.
#[derive(Clone, Debug, PartialEq)]
pub struct CoalescedMove {
    pub points: Vec<Pos2>,
}

/// Longest bundle that is expanded; a longer one is thinned out from its start.
const MAX_POINTS_PER_MOVE: usize = 64;

/// Delivered events carry whole CSS pixels, the bundled positions carry fractions.
const MATCH_TOLERANCE_PX: f32 = 1.5;

/// Finds the next report that belongs to the move event at `pos` (egui points).
fn find(moves: &[CoalescedMove], from: usize, pos: Pos2, zoom: f32) -> Option<usize> {
    let tolerance = MATCH_TOLERANCE_PX / zoom;
    moves.iter().enumerate().skip(from).find_map(|(i, m)| {
        let end = m.points.last()?;
        let end = Pos2::new(end.x / zoom, end.y / zoom);
        ((end.x - pos.x).abs() <= tolerance && (end.y - pos.y).abs() <= tolerance).then_some(i)
    })
}

fn points_of(m: &CoalescedMove, zoom: f32) -> impl Iterator<Item = Pos2> + '_ {
    let skip = m.points.len().saturating_sub(MAX_POINTS_PER_MOVE);
    m.points
        .iter()
        .skip(skip)
        .filter(|p| p.x.is_finite() && p.y.is_finite())
        .map(move |p| Pos2::new(p.x / zoom, p.y / zoom))
}

/// Replaces every reported `PointerMoved` and touch move with the full run of its positions.
///
/// `zoom` is the toolkit's zoom factor (CSS pixels per point). Events without a report, and
/// reports without an event, are left alone.
pub(crate) fn expand_coalesced_moves(events: &mut Vec<Event>, moves: &[CoalescedMove], zoom: f32) {
    if moves.is_empty() || !zoom.is_finite() || zoom <= 0.0 {
        return;
    }
    // One browser move can show up both as a pointer move and as a touch move: two cursors.
    let mut next_pointer = 0;
    let mut next_touch = 0;
    let mut out =
        Vec::with_capacity(events.len() + moves.iter().map(|m| m.points.len()).sum::<usize>());
    for event in events.drain(..) {
        match event {
            Event::PointerMoved(pos) => match find(moves, next_pointer, pos, zoom) {
                Some(i) => {
                    next_pointer = i + 1;
                    if let Some(m) = moves.get(i) {
                        out.extend(points_of(m, zoom).map(Event::PointerMoved));
                    }
                }
                None => out.push(event),
            },
            Event::Touch {
                device_id,
                id,
                phase: TouchPhase::Move,
                pos,
                force,
            } => match find(moves, next_touch, pos, zoom) {
                Some(i) => {
                    next_touch = i + 1;
                    if let Some(m) = moves.get(i) {
                        out.extend(points_of(m, zoom).map(|pos| Event::Touch {
                            device_id,
                            id,
                            phase: TouchPhase::Move,
                            pos,
                            force,
                        }));
                    }
                }
                None => out.push(event),
            },
            other => out.push(other),
        }
    }
    *events = out;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moved(x: f32, y: f32) -> Event {
        Event::PointerMoved(Pos2::new(x, y))
    }

    fn report(points: &[(f32, f32)]) -> CoalescedMove {
        CoalescedMove {
            points: points.iter().map(|&(x, y)| Pos2::new(x, y)).collect(),
        }
    }

    fn touch(phase: TouchPhase, x: f32, y: f32) -> Event {
        Event::Touch {
            device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(7),
            phase,
            pos: Pos2::new(x, y),
            force: Some(0.5),
        }
    }

    #[test]
    fn a_delivered_move_becomes_the_whole_run_of_positions() {
        let mut events = vec![moved(40.0, 10.0)];
        let moves = [report(&[(10.0, 10.0), (20.5, 14.0), (40.25, 10.5)])];
        expand_coalesced_moves(&mut events, &moves, 1.0);
        assert_eq!(
            events,
            vec![moved(10.0, 10.0), moved(20.5, 14.0), moved(40.25, 10.5)]
        );
    }

    #[test]
    fn pointer_and_touch_moves_of_one_browser_event_are_both_expanded() {
        let mut events = vec![
            moved(20.0, 0.0),
            touch(TouchPhase::Move, 20.0, 0.0),
            moved(40.0, 0.0),
            touch(TouchPhase::Move, 40.0, 0.0),
        ];
        let moves = [
            report(&[(10.0, 0.0), (20.0, 0.0)]),
            report(&[(30.0, 0.0), (40.0, 0.0)]),
        ];
        expand_coalesced_moves(&mut events, &moves, 1.0);
        let pointer: Vec<f32> = events
            .iter()
            .filter_map(|e| match e {
                Event::PointerMoved(p) => Some(p.x),
                _ => None,
            })
            .collect();
        let touches: Vec<f32> = events
            .iter()
            .filter_map(|e| match e {
                Event::Touch { pos, force, .. } => {
                    assert_eq!(*force, Some(0.5));
                    Some(pos.x)
                }
                _ => None,
            })
            .collect();
        assert_eq!(pointer, vec![10.0, 20.0, 30.0, 40.0]);
        assert_eq!(touches, vec![10.0, 20.0, 30.0, 40.0]);
    }

    #[test]
    fn interface_zoom_is_taken_into_account() {
        let mut events = vec![moved(20.0, 10.0)];
        let moves = [report(&[(20.0, 20.0), (40.0, 20.0)])];
        expand_coalesced_moves(&mut events, &moves, 2.0);
        assert_eq!(events, vec![moved(10.0, 10.0), moved(20.0, 10.0)]);
    }

    #[test]
    fn unrelated_events_and_reports_are_left_alone() {
        let events = vec![
            moved(500.0, 500.0),
            touch(TouchPhase::Start, 10.0, 10.0),
            Event::PointerGone,
        ];
        let mut out = events.clone();
        expand_coalesced_moves(&mut out, &[report(&[(1.0, 1.0), (10.0, 10.0)])], 1.0);
        assert_eq!(out, events);
    }

    #[test]
    fn hostile_reports_do_no_harm() {
        let events = vec![moved(5.0, 5.0)];
        for zoom in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            let mut out = events.clone();
            expand_coalesced_moves(&mut out, &[report(&[(5.0, 5.0)])], zoom);
            assert_eq!(out, events);
        }
        let mut out = events.clone();
        expand_coalesced_moves(&mut out, &[report(&[]), report(&[(f32::NAN, 1.0)])], 1.0);
        assert_eq!(out, events);
        let mut long = vec![(1.0, 1.0); 10_000];
        long.push((5.0, 5.0));
        let mut out = events.clone();
        expand_coalesced_moves(&mut out, &[report(&long)], 1.0);
        assert_eq!(out.len(), MAX_POINTS_PER_MOVE);
    }
}
