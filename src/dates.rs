//! Fechas para mostrar: de un instante (`Timestamp`) a "10:42", "yesterday",
//! "Monday, Nov 30, 16:45"… en inglés y en la zona horaria de `now`.

use jiff::civil::Date;
use jiff::{Timestamp, ZonedDateTime};

use crate::model::Group;

const WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const WEEKDAYS_SHORT: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn local(at: Timestamp, now: &ZonedDateTime) -> ZonedDateTime {
    at.to_zoned_datetime(now.time_zone().clone())
}

/// Días de calendario entre `at` y hoy (negativo si es del futuro).
fn days_ago(at: &ZonedDateTime, now: &ZonedDateTime) -> i32 {
    (now.date() - at.date()).get_days()
}

fn weekday_name(d: Date, table: &[&'static str; 7]) -> &'static str {
    table[d.weekday().to_monday_zero_offset() as usize]
}

fn month_name(d: Date) -> &'static str {
    MONTHS[d.month() as usize - 1]
}

/// En qué grupo de la lista cae un correo.
pub fn group(at: Timestamp, now: &ZonedDateTime) -> Group {
    match days_ago(&local(at, now), now) {
        ..=0 => Group::Today,
        1 => Group::Yesterday,
        2..=6 => Group::ThisWeek,
        _ => Group::Earlier,
    }
}

/// Etiqueta corta de la lista: "10:42", "yesterday", "Mon", "Dec 3" o "Dec 2025".
pub fn short(at: Timestamp, now: &ZonedDateTime) -> String {
    let t = local(at, now);
    match group(at, now) {
        Group::Today => format!("{:02}:{:02}", t.hour(), t.minute()),
        Group::Yesterday => "yesterday".to_string(),
        Group::ThisWeek => weekday_name(t.date(), &WEEKDAYS_SHORT).to_string(),
        Group::Earlier if t.year() == now.year() => format!("{} {}", month_name(t.date()), t.day()),
        Group::Earlier => format!("{} {}", month_name(t.date()), t.year()),
    }
}

/// Fecha completa del lector: "today, 10:42", "yesterday, 21:08", "Monday, Nov 30, 16:45".
pub fn long(at: Timestamp, now: &ZonedDateTime) -> String {
    let t = local(at, now);
    let hm = format!("{:02}:{:02}", t.hour(), t.minute());
    match group(at, now) {
        Group::Today => format!("today, {hm}"),
        Group::Yesterday => format!("yesterday, {hm}"),
        _ => {
            let year = if t.year() == now.year() { String::new() } else { format!(" {}", t.year()) };
            format!("{}, {} {}{year}, {hm}", weekday_name(t.date(), &WEEKDAYS), month_name(t.date()), t.day())
        }
    }
}

/// Fecha absoluta, para el encabezado de un correo reenviado: "Thursday, Dec 10 2026, 10:42".
pub fn full(at: Timestamp, now: &ZonedDateTime) -> String {
    let t = local(at, now);
    format!("{}, {} {} {}, {:02}:{:02}", weekday_name(t.date(), &WEEKDAYS), month_name(t.date()), t.day(), t.year(), t.hour(), t.minute())
}

/// El día de hoy, para el título del resumen: "Monday, Dec 7".
pub fn today(now: &ZonedDateTime) -> String {
    format!("{}, {} {}", weekday_name(now.date(), &WEEKDAYS), month_name(now.date()), now.day())
}

/// Cuántos días atrás cae `at` (0 = hoy). Para la gráfica de actividad.
pub fn day_offset(at: Timestamp, now: &ZonedDateTime) -> i32 {
    days_ago(&local(at, now), now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;
    use jiff::tz::Offset;

    /// Lunes 7 de diciembre de 2026, 12:30, en UTC-5 (sin horario de verano).
    fn now() -> ZonedDateTime {
        date(2026, 12, 7).at(12, 30, 0, 0).to_zoned_datetime(Offset::constant(-5).to_time_zone()).unwrap()
    }

    fn at(y: i16, m: i8, d: i8, h: i8, min: i8) -> Timestamp {
        date(y, m, d).at(h, min, 0, 0).to_zoned_datetime(Offset::constant(-5).to_time_zone()).unwrap().timestamp()
    }

    #[test]
    fn groups_by_calendar_day_not_by_24_hours() {
        let n = now();
        assert_eq!(group(at(2026, 12, 7, 0, 5), &n), Group::Today);
        // 13 horas antes, pero de otro día: ayer.
        assert_eq!(group(at(2026, 12, 6, 23, 59), &n), Group::Yesterday);
        assert_eq!(group(at(2026, 12, 5, 9, 0), &n), Group::ThisWeek);
        assert_eq!(group(at(2026, 12, 1, 8, 0), &n), Group::ThisWeek);
        assert_eq!(group(at(2026, 11, 30, 23, 0), &n), Group::Earlier);
        // Un correo con la hora adelantada (reloj mal puesto) no cae en el futuro.
        assert_eq!(group(at(2026, 12, 8, 3, 0), &n), Group::Today);
    }

    #[test]
    fn short_labels() {
        let n = now();
        assert_eq!(short(at(2026, 12, 7, 10, 42), &n), "10:42");
        assert_eq!(short(at(2026, 12, 7, 7, 5), &n), "07:05");
        assert_eq!(short(at(2026, 12, 6, 21, 8), &n), "yesterday");
        assert_eq!(short(at(2026, 12, 4, 16, 45), &n), "Fri");
        assert_eq!(short(at(2026, 11, 26, 10, 20), &n), "Nov 26");
        assert_eq!(short(at(2025, 12, 24, 10, 20), &n), "Dec 2025");
    }

    #[test]
    fn long_labels() {
        let n = now();
        assert_eq!(long(at(2026, 12, 7, 10, 42), &n), "today, 10:42");
        assert_eq!(long(at(2026, 12, 6, 21, 8), &n), "yesterday, 21:08");
        assert_eq!(long(at(2026, 12, 4, 16, 45), &n), "Friday, Dec 4, 16:45");
        assert_eq!(long(at(2025, 3, 3, 9, 0), &n), "Monday, Mar 3 2025, 09:00");
    }

    #[test]
    fn today_title_and_day_offsets() {
        let n = now();
        assert_eq!(today(&n), "Monday, Dec 7");
        assert_eq!(day_offset(at(2026, 12, 7, 1, 0), &n), 0);
        assert_eq!(day_offset(at(2026, 11, 24, 1, 0), &n), 13);
    }

    #[test]
    fn uses_the_zone_of_now_not_utc() {
        // 03:00 UTC del día 7 son las 22:00 del día 6 en UTC-5.
        let utc_3am = Timestamp::from_second(date(2026, 12, 7).at(3, 0, 0, 0).to_zoned_datetime(jiff::tz::TimeZone::UTC).unwrap().timestamp().as_second()).unwrap();
        assert_eq!(group(utc_3am, &now()), Group::Yesterday);
        assert_eq!(short(utc_3am, &now()), "yesterday");
    }
}
