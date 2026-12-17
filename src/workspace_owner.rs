//! Exclusive per-monitor workspaces: a workspace number belongs to at most one monitor, its
//! home. Pure bookkeeping on monitor handles and rectangles, so it can be tested anywhere;
//! `windows::workspaces` does the window work.
use std::collections::{HashMap, HashSet};

/// What asking for a workspace number means for the monitor that asked.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The asking monitor already shows it.
    Here,
    /// The number is free: the asking monitor takes it.
    Claim,
    /// Another monitor is the home of the number: go there.
    GoTo(isize),
}

/// `shown` is the workspace each monitor shows; `hidden_home` the home of every hidden
/// workspace that holds windows (the monitor they were parked from).
pub fn resolve(shown: &HashMap<isize, usize>, hidden_home: &HashMap<usize, isize>, asking: isize, wanted: usize) -> Outcome {
    if shown.get(&asking) == Some(&wanted) {
        return Outcome::Here;
    }
    // Two monitors never show one number, but a stale map must still give one answer.
    let shown_by = shown.iter().filter(|&(&monitor, &number)| number == wanted && monitor != asking).map(|(&monitor, _)| monitor).min();
    match (shown_by, hidden_home.get(&wanted)) {
        (Some(monitor), _) => Outcome::GoTo(monitor),
        (None, Some(&home)) if home != asking => Outcome::GoTo(home),
        _ => Outcome::Claim,
    }
}

/// Gives each monitor that shows nothing yet a workspace number (from 0). The focused one
/// keeps `current`; the others take the lowest free numbers, left to right. A number is not
/// free when a monitor shows it or when `reserved` (hidden with windows) does. A monitor
/// stays without one when all `limit` numbers are taken.
pub fn seed(shown: &mut HashMap<isize, usize>, left_to_right: &[isize], focus: isize, current: usize, reserved: &[usize], limit: usize) {
    let taken = |shown: &HashMap<isize, usize>, number: usize| shown.values().any(|&n| n == number) || reserved.contains(&number);
    if left_to_right.contains(&focus) && !shown.contains_key(&focus) && current < limit && !taken(shown, current) {
        shown.insert(focus, current);
    }
    for &monitor in left_to_right {
        if shown.contains_key(&monitor) {
            continue;
        }
        if let Some(number) = (0..limit).find(|&number| !taken(shown, number)) {
            shown.insert(monitor, number);
        }
    }
}

/// Forgets monitors that are no longer connected, so they cannot own a number forever.
pub fn prune(shown: &mut HashMap<isize, usize>, live: &[isize]) {
    shown.retain(|monitor, _| live.contains(monitor));
}

/// Makes the numbers distinct, for a map taken over from another copy. `keep` keeps its
/// number; the others, left to right, keep theirs unless an earlier monitor has it, and then
/// take the lowest free number (or none).
pub fn dedupe(shown: &mut HashMap<isize, usize>, keep: isize, left_to_right: &[isize], limit: usize) {
    let order: Vec<isize> = std::iter::once(keep).chain(left_to_right.iter().copied().filter(|&m| m != keep)).collect();
    let mut kept = HashSet::new();
    let mut duplicates = vec![];
    for monitor in order {
        match shown.get(&monitor) {
            Some(&number) if !kept.insert(number) => duplicates.push(monitor),
            _ => {}
        }
    }
    for monitor in duplicates {
        match (0..limit).find(|number| !kept.contains(number)) {
            Some(number) => {
                kept.insert(number);
                shown.insert(monitor, number);
            }
            None => {
                shown.remove(&monitor);
            }
        }
    }
}

/// Moves a window rectangle `[left, top, right, bottom]` from one work area to another by the
/// difference of their origins, then back inside the target. Never resizes (a window larger
/// than the target sits at its top left).
pub fn translate(rect: [i32; 4], from_work: [i32; 4], to_work: [i32; 4]) -> [i32; 4] {
    let [left, top, right, bottom] = rect;
    let (width, height) = (right - left, bottom - top);
    let x = (left + to_work[0] - from_work[0]).min(to_work[2] - width).max(to_work[0]);
    let y = (top + to_work[1] - from_work[1]).min(to_work[3] - height).max(to_work[1]);
    [x, y, x + width, y + height]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(pairs: &[(isize, usize)]) -> HashMap<isize, usize> {
        pairs.iter().copied().collect()
    }
    fn homes(pairs: &[(usize, isize)]) -> HashMap<usize, isize> {
        pairs.iter().copied().collect()
    }

    #[test]
    fn asking_for_the_number_it_shows_stays_here() {
        assert_eq!(resolve(&shown(&[(1, 2), (2, 3)]), &homes(&[]), 1, 2), Outcome::Here);
    }

    #[test]
    fn a_number_another_monitor_shows_goes_there() {
        assert_eq!(resolve(&shown(&[(1, 2), (2, 3)]), &homes(&[]), 1, 3), Outcome::GoTo(2));
    }

    #[test]
    fn a_hidden_number_with_windows_goes_to_the_monitor_they_were_parked_from() {
        assert_eq!(resolve(&shown(&[(1, 0), (2, 1)]), &homes(&[(5, 2)]), 1, 5), Outcome::GoTo(2));
    }

    #[test]
    fn a_hidden_number_homed_on_the_asking_monitor_is_its_own() {
        assert_eq!(resolve(&shown(&[(1, 0), (2, 1)]), &homes(&[(5, 1)]), 1, 5), Outcome::Claim);
    }

    #[test]
    fn a_free_number_is_claimed() {
        assert_eq!(resolve(&shown(&[(1, 0), (2, 1)]), &homes(&[]), 2, 7), Outcome::Claim);
    }

    #[test]
    fn a_number_outside_every_map_is_free() {
        assert_eq!(resolve(&shown(&[(1, 0)]), &homes(&[]), 1, 99), Outcome::Claim);
    }

    #[test]
    fn a_monitor_that_shows_nothing_yet_can_ask() {
        assert_eq!(resolve(&shown(&[]), &homes(&[]), 1, 0), Outcome::Claim);
    }

    #[test]
    fn what_a_monitor_shows_beats_a_hidden_home() {
        assert_eq!(resolve(&shown(&[(1, 0), (2, 4)]), &homes(&[(4, 3)]), 1, 4), Outcome::GoTo(2));
    }

    #[test]
    fn a_stale_map_with_two_monitors_on_one_number_still_gives_one_answer() {
        assert_eq!(resolve(&shown(&[(1, 0), (2, 4), (3, 4)]), &homes(&[]), 1, 4), Outcome::GoTo(2));
    }

    #[test]
    fn one_monitor_is_seeded_with_the_current_workspace() {
        let mut map = shown(&[]);
        seed(&mut map, &[1], 1, 4, &[], 10);
        assert_eq!(map, shown(&[(1, 4)]));
    }

    #[test]
    fn the_focused_monitor_keeps_the_current_workspace_and_the_rest_take_the_lowest_free() {
        let mut map = shown(&[]);
        seed(&mut map, &[10, 20, 30], 20, 0, &[], 10);
        assert_eq!(map, shown(&[(20, 0), (10, 1), (30, 2)]));
    }

    #[test]
    fn seeding_the_first_monitor_focused_gives_one_and_two() {
        let mut map = shown(&[]);
        seed(&mut map, &[10, 20], 10, 0, &[], 10);
        assert_eq!(map, shown(&[(10, 0), (20, 1)]));
    }

    #[test]
    fn seeding_leaves_monitors_that_already_show_something() {
        let mut map = shown(&[(10, 3)]);
        seed(&mut map, &[10, 20], 20, 3, &[], 10);
        assert_eq!(map, shown(&[(10, 3), (20, 0)]));
    }

    #[test]
    fn seeding_skips_numbers_hidden_with_windows() {
        let mut map = shown(&[]);
        seed(&mut map, &[10, 20], 10, 0, &[1], 10);
        assert_eq!(map, shown(&[(10, 0), (20, 2)]));
    }

    #[test]
    fn more_monitors_than_workspaces_leaves_the_rest_without() {
        let mut map = shown(&[]);
        seed(&mut map, &[1, 2, 3], 1, 0, &[], 2);
        assert_eq!(map, shown(&[(1, 0), (2, 1)]));
    }

    #[test]
    fn a_current_workspace_past_the_limit_is_not_used() {
        let mut map = shown(&[]);
        seed(&mut map, &[1], 1, 10, &[], 10);
        assert_eq!(map, shown(&[(1, 0)]));
    }

    #[test]
    fn an_unplugged_monitor_stops_owning_its_number() {
        let mut map = shown(&[(1, 0), (2, 1)]);
        prune(&mut map, &[1]);
        assert_eq!(map, shown(&[(1, 0)]));
        assert_eq!(resolve(&map, &homes(&[]), 1, 1), Outcome::Claim);
    }

    #[test]
    fn duplicates_give_way_to_the_kept_monitor_then_to_the_left() {
        let mut map = shown(&[(10, 2), (20, 2), (30, 2)]);
        dedupe(&mut map, 30, &[10, 20, 30], 10);
        assert_eq!(map, shown(&[(30, 2), (10, 0), (20, 1)]));
    }

    #[test]
    fn distinct_numbers_are_left_alone() {
        let mut map = shown(&[(10, 2), (20, 3)]);
        dedupe(&mut map, 20, &[10, 20], 10);
        assert_eq!(map, shown(&[(10, 2), (20, 3)]));
    }

    #[test]
    fn a_duplicate_with_no_free_number_is_dropped() {
        let mut map = shown(&[(1, 0), (2, 0)]);
        dedupe(&mut map, 1, &[1, 2], 1);
        assert_eq!(map, shown(&[(1, 0)]));
    }

    #[test]
    fn a_window_keeps_its_place_relative_to_the_work_area_origin() {
        assert_eq!(translate([100, 50, 400, 350], [0, 0, 1920, 1080], [1920, 0, 3840, 1080]), [2020, 50, 2320, 350]);
    }

    #[test]
    fn a_window_moves_to_a_monitor_left_of_the_primary() {
        assert_eq!(translate([100, 100, 500, 400], [0, 0, 1920, 1080], [-1280, 0, 0, 1024]), [-1180, 100, -780, 400]);
    }

    #[test]
    fn a_window_is_clamped_inside_a_smaller_target() {
        assert_eq!(translate([1500, 700, 1900, 1000], [0, 0, 1920, 1080], [1920, 0, 2920, 800]), [2520, 500, 2920, 800]);
    }

    #[test]
    fn a_window_larger_than_the_target_is_not_resized_and_sits_at_the_top_left() {
        assert_eq!(translate([0, 0, 1500, 900], [0, 0, 1920, 1080], [1920, 0, 2720, 600]), [1920, 0, 3420, 900]);
    }

    #[test]
    fn a_window_partly_outside_the_source_is_pulled_in() {
        assert_eq!(translate([-50, -20, 250, 180], [0, 0, 1920, 1080], [2000, 0, 3920, 1080]), [2000, 0, 2300, 200]);
    }
}
