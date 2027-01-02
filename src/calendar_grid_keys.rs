//! Where a key leads in the calendar's day, week and month views (#2223),
//! independent of widgets.
use crate::{CalendarDay, CalendarEventRow, CalendarGrid, CalendarMove, CalendarStop};
use crate::{CalendarStopKind as Kind, CalendarTimedBlock};
use slint::{Model, ModelRc};

/// The stops of a day from top to bottom, the day itself first. None while the
/// day doesn't show.
///
/// The places of all that shows count the days, then the bars, then each
/// day's "+N more", then the blocks.
fn stops(grid: &CalendarGrid, date: &str) -> Option<Vec<CalendarStop>> {
    let days = grid.days.row_count();
    let bars = grid.bars.row_count();
    let column = grid.days.iter().position(|day| day.iso_date == date)?;
    let here = column as i32;
    let stop = |kind, event, minutes, item: usize| CalendarStop {
        iso_date: date.into(),
        kind,
        event,
        minutes,
        place: 0,
        item: item as i32,
    };
    let nothing = CalendarEventRow::default;
    let mut stops = vec![stop(Kind::Day, nothing(), -1, column)];

    let mut above: Vec<_> = grid
        .bars
        .iter()
        .enumerate()
        .filter(|(_, bar)| (bar.column..bar.column + bar.span).contains(&here))
        .filter(|(_, bar)| bar.lane < grid.lanes)
        .collect();
    above.sort_by_key(|(_, bar)| bar.lane);
    stops.extend(
        above
            .into_iter()
            .map(|(index, bar)| stop(Kind::Event, bar.event, -1, days + index)),
    );
    let day = grid.days.row_data(column)?;
    if day.more_from.row_data(grid.lanes.max(0) as usize) > Some(0) {
        stops.push(stop(Kind::More, nothing(), -1, days + bars + column));
    }
    let mut hours: Vec<(usize, CalendarTimedBlock)> = grid
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| block.column == here)
        .collect();
    hours.sort_by_key(|(_, block)| (block.start_minutes, block.lane));
    stops.extend(hours.into_iter().map(|(index, block)| {
        let item = 2 * days + bars + index;
        stop(Kind::Event, block.event, block.start_minutes, item)
    }));
    for (place, stop) in stops.iter_mut().enumerate() {
        stop.place = place as i32;
    }
    Some(stops)
}

/// One date of a series has its event's id and a RECURRENCE-ID of its own.
fn same_event(one: &CalendarEventRow, other: &CalendarEventRow) -> bool {
    one.id == other.id && one.recurrence_id == other.recurrence_id
}

fn same(one: &CalendarStop, other: &CalendarStop) -> bool {
    one.kind == other.kind && (one.kind != Kind::Event || same_event(&one.event, &other.event))
}

/// The stop a key leads to. Up and down go through a day and end there.
pub(crate) fn target(grid: CalendarGrid, at: CalendarStop, to: CalendarMove) -> CalendarStop {
    let Some(stops) = stops(&grid, &at.iso_date) else {
        return CalendarStop { item: -1, ..at };
    };
    let last = stops.len() - 1;
    let arrives = at.item < 0;
    // An event that went leaves its place to the one that follows, or else to
    // the last of the day.
    let found = stops.iter().position(|stop| same(stop, &at));
    let here = match found {
        Some(place) if !arrives || at.kind != Kind::Day => place,
        _ if arrives => beside(&stops, at.minutes),
        _ => (at.place.max(0) as usize).min(last),
    };
    let place = match to {
        CalendarMove::Stay => here,
        CalendarMove::Enter => last.min(1),
        // An edit of a whole series can name its dates anew.
        CalendarMove::Saved => found
            .or_else(|| {
                let of_series =
                    |stop: &CalendarStop| stop.kind == Kind::Event && stop.event.id == at.event.id;
                stops.iter().position(of_series)
            })
            .unwrap_or(0),
        CalendarMove::Up => here.saturating_sub(1),
        CalendarMove::Down => (here + 1).min(last),
    };
    let there = stops[place].clone();
    // To the side the time first kept stays, and not the event's.
    let minutes = if to == CalendarMove::Stay && (arrives || found.is_some()) {
        at.minutes
    } else {
        there.minutes
    };
    CalendarStop { minutes, ..there }
}

/// The event that starts nearest to this time, the earlier of two as near, or
/// the day.
fn beside(stops: &[CalendarStop], minutes: i32) -> usize {
    if minutes < 0 {
        return 0;
    }
    stops
        .iter()
        .enumerate()
        .filter(|(_, stop)| stop.minutes >= 0)
        .min_by_key(|(_, stop)| (stop.minutes - minutes).abs())
        .map_or(0, |(place, _)| place)
}

/// Where a day is in the month that shows, or -1.
pub(crate) fn month_place(days: ModelRc<CalendarDay>, date: slint::SharedString) -> i32 {
    days.iter()
        .position(|day| day.iso_date == date)
        .map_or(-1, |place| place as i32)
}

/// Where an event is in a day's list, or else what took its place, or -1 in an
/// empty list.
pub(crate) fn list_place(
    events: ModelRc<CalendarEventRow>,
    event: CalendarEventRow,
    place: i32,
) -> i32 {
    events
        .iter()
        .position(|other| same_event(&other, &event))
        .map_or(place.max(0), |place| place as i32)
        .min(events.row_count() as i32 - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CalendarBar, CalendarWeekDay};
    use CalendarMove::{Down, Enter, Stay, Up};

    fn event(id: i32, recurrence: &str) -> CalendarEventRow {
        CalendarEventRow {
            id,
            recurrence_id: recurrence.into(),
            ..Default::default()
        }
    }

    fn bar(id: i32, column: i32, span: i32, lane: i32) -> CalendarBar {
        CalendarBar {
            event: event(id, ""),
            column,
            span,
            lane,
            ..Default::default()
        }
    }

    fn block(event: CalendarEventRow, column: i32, start_minutes: i32) -> CalendarTimedBlock {
        CalendarTimedBlock {
            event,
            column,
            start_minutes,
            ..Default::default()
        }
    }

    /// Three days. The first has an event over two days, one that doesn't fit
    /// and two dates of one series. The second has no event of its own.
    fn grid() -> CalendarGrid {
        let day = |day: i32, more: [i32; 2]| CalendarWeekDay {
            iso_date: format!("2026-12-{day}").into(),
            more_from: ModelRc::from(more),
            ..Default::default()
        };
        CalendarGrid {
            days: ModelRc::from([day(14, [2, 1]), day(15, [1, 0]), day(16, [0, 0])]),
            bars: ModelRc::from([bar(1, 0, 2, 0), bar(3, 0, 1, 1)]),
            lanes: 1,
            blocks: ModelRc::from([
                block(event(2, "2000"), 0, 900),
                block(event(2, "1000"), 0, 540),
                block(event(4, ""), 2, 870),
                block(event(5, ""), 2, 600),
            ]),
        }
    }

    fn on(date: &str) -> CalendarStop {
        CalendarStop {
            iso_date: date.into(),
            minutes: -1,
            item: -1,
            ..Default::default()
        }
    }

    fn name(stop: &CalendarStop) -> String {
        match stop.kind {
            Kind::Day => format!("day {}", stop.item),
            Kind::More => format!("more {}", stop.item),
            Kind::Event => format!(
                "{}/{} {}",
                stop.event.id, stop.event.recurrence_id, stop.item
            ),
        }
    }

    #[test]
    fn up_and_down_go_through_a_day_and_end_there() {
        let all = ["day 0", "1/ 3", "more 5", "2/1000 9", "2/2000 8"];
        let mut at = target(grid(), on("2026-12-14"), Stay);
        assert_eq!(name(&at), all[0]);
        for (place, stop) in all.iter().enumerate().skip(1) {
            at = target(grid(), at, Down);
            assert_eq!((name(&at).as_str(), at.place), (*stop, place as i32));
        }
        assert_eq!(target(grid(), at.clone(), Down), at);
        for stop in all.iter().rev().skip(1) {
            at = target(grid(), at, Up);
            assert_eq!(name(&at), *stop);
        }
        assert_eq!(target(grid(), at.clone(), Up), at);
        assert_eq!(name(&target(grid(), at, Enter)), all[1]);
        // A day without events has only itself.
        let mut empty = grid();
        empty.bars = ModelRc::default();
        for to in [Enter, Down, Up, Stay] {
            let at = target(empty.clone(), on("2026-12-15"), to);
            assert_eq!((name(&at).as_str(), at.minutes), ("day 1", -1));
        }
    }

    #[test]
    fn to_the_side_the_time_stays_across_an_empty_day() {
        let come = |date: &str, minutes| {
            let at = CalendarStop {
                minutes,
                ..on(date)
            };
            target(grid(), at, Stay)
        };
        let empty = come("2026-12-15", 880);
        assert_eq!((empty.kind, empty.minutes), (Kind::Day, 880));
        // Also once a sync lists the events anew.
        let empty = target(grid(), empty, Stay);
        assert_eq!((empty.item, empty.minutes), (1, 880));
        let there = come("2026-12-16", empty.minutes);
        // The time first kept, and not the event's.
        assert_eq!((there.event.id, there.minutes), (4, 880));
        assert_eq!(come("2026-12-16", 700).event.id, 5);
        // The earlier of two as near.
        assert_eq!(come("2026-12-16", 735).event.id, 5);
        // From the day itself it goes to the day.
        assert_eq!(come("2026-12-16", -1).kind, Kind::Day);
        // A day that doesn't show yet keeps the time until it does.
        let later = come("2026-12-21", 880);
        assert_eq!((later.item, later.minutes), (-1, 880));
    }

    #[test]
    fn what_takes_the_place_of_a_gone_event_has_the_keyboard() {
        let mut grid = grid();
        let first = target(grid.clone(), on("2026-12-14"), Enter);
        let more = target(grid.clone(), first.clone(), Down);
        let early = target(grid.clone(), more, Down);
        assert_eq!(name(&early), "2/1000 9");
        // Listed in another order it is the same event at another place.
        grid.blocks = ModelRc::from([block(event(2, "1000"), 0, 540)]);
        assert_eq!(name(&target(grid.clone(), early.clone(), Stay)), "2/1000 8");
        // The other date of the same series isn't the same event.
        grid.blocks = ModelRc::from([block(event(2, "2000"), 0, 900)]);
        assert_eq!(name(&target(grid.clone(), early.clone(), Stay)), "2/2000 8");
        grid.blocks = ModelRc::default();
        assert_eq!(target(grid.clone(), early.clone(), Stay).kind, Kind::More);
        grid.bars = ModelRc::default();
        grid.lanes = 9;
        assert_eq!(target(grid.clone(), early, Stay).kind, Kind::Day);
        // An event over two days stands on each of them.
        let day = on("2026-12-15");
        let second = target(self::grid(), day, Enter);
        assert_eq!(second.event.id, first.event.id);
        assert_eq!(second.item, first.item);
        assert_ne!(second.iso_date, first.iso_date);
    }

    #[test]
    fn a_list_keeps_its_event_or_the_place() {
        let list = ModelRc::from([event(1, ""), event(2, "1000"), event(2, "2000")]);
        assert_eq!(list_place(list.clone(), event(2, "2000"), 0), 2);
        assert_eq!(list_place(list.clone(), event(7, ""), 1), 1);
        assert_eq!(list_place(list, event(7, ""), 9), 2);
        assert_eq!(list_place(ModelRc::default(), event(7, ""), 1), -1);
    }
}
