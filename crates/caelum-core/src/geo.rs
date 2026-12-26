// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Places on the map: as `geo:` addresses (RFC 5870), which both protocols
//! send them as, and as people write them.

use std::sync::Arc;

use async_channel::Receiver;

/// Follows the device as it moves, once called, until what it gave is
/// dropped.
#[cfg(not(target_family = "wasm"))]
pub type LocationFollower = Arc<dyn Fn() -> Following + Send + Sync>;
/// Follows the device as it moves, once called, until what it gave is
/// dropped.
#[cfg(target_family = "wasm")]
pub type LocationFollower = Arc<dyn Fn() -> Following>;

/// Where the device is, as it moves. Dropping this stops looking.
pub struct Following {
    /// Each place, or why there will be none, for the user, which ends it.
    /// It closes without a word when the user does not allow it.
    pub places: Receiver<Result<Location, String>>,
    _stop: Stop,
}

#[cfg(not(target_family = "wasm"))]
type StopFollowing = Box<dyn FnOnce() + Send + Sync>;
#[cfg(target_family = "wasm")]
type StopFollowing = Box<dyn FnOnce()>;

struct Stop(Option<StopFollowing>);

impl Drop for Stop {
    fn drop(&mut self) {
        if let Some(stop) = self.0.take() {
            stop();
        }
    }
}

impl Following {
    /// `stop` runs once nobody wants to know any more.
    pub fn new(
        places: Receiver<Result<Location, String>>,
        #[cfg(not(target_family = "wasm"))] stop: impl FnOnce() + Send + Sync + 'static,
        #[cfg(target_family = "wasm")] stop: impl FnOnce() + 'static,
    ) -> Self {
        Self {
            places,
            _stop: Stop(Some(Box::new(stop))),
        }
    }
}

/// The user's live location in a conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveShare {
    pub conversation: crate::ConversationId,
    /// When it ends, in milliseconds since the epoch; `None` while the
    /// device finds out where it is, before anyone sees anything.
    pub until_ms: Option<i64>,
}

/// A place someone shared.
#[derive(Clone, Debug, PartialEq)]
pub struct Location {
    /// Degrees north of the equator, -90 to 90.
    pub latitude: f64,
    /// Degrees east of Greenwich, -180 to 180.
    pub longitude: f64,
    /// How many metres off it may be.
    pub accuracy: Option<f64>,
    /// What is there, in the sender's words.
    pub description: Option<String>,
    /// For a location that follows its sender (Matrix), when it stops, in
    /// milliseconds since the epoch; in the past once it has.
    pub live_until: Option<i64>,
}

impl Location {
    /// A place, if there is one with these coordinates.
    pub fn new(latitude: f64, longitude: f64) -> Option<Self> {
        ((-90. ..=90.).contains(&latitude) && (-180. ..=180.).contains(&longitude)).then_some(
            Self {
                latitude,
                longitude,
                accuracy: None,
                description: None,
                live_until: None,
            },
        )
    }

    /// Reads a `geo:` address, on its own. Android's `?q=` form counts too,
    /// whose place comes after zeros where the path has none.
    pub fn from_uri(uri: &str) -> Option<Self> {
        let uri = uri.trim();
        let scheme = uri.get(..4)?;
        if !scheme.eq_ignore_ascii_case("geo:") || uri.contains(char::is_whitespace) {
            return None;
        }
        let (path, query) = uri[4..].split_once('?').unwrap_or((&uri[4..], ""));
        let mut parts = path.split(';');
        let mut place = pair(parts.next()?)?;
        for part in parts {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            match name.to_ascii_lowercase().as_str() {
                // Another way to say where: these degrees are not that.
                "crs" if !value.eq_ignore_ascii_case("wgs84") => return None,
                "u" => {
                    place.accuracy = value
                        .parse()
                        .ok()
                        .filter(|u: &f64| u.is_finite() && *u >= 0.)
                }
                _ => {}
            }
        }
        let asked = parameter(query, "q").and_then(|q| pair(q.split('(').next()?));
        if let Some(asked) = asked.filter(|_| place.latitude == 0. && place.longitude == 0.) {
            place = asked;
        }
        Some(place)
    }

    /// Reads a place as the user gives it: coordinates such as
    /// `52.5, 13.4` or `52.5° N 13.4° E`, a `geo:` address, or a link to it
    /// on OpenStreetMap, Google Maps or Apple Maps.
    pub fn from_input(input: &str) -> Option<Self> {
        let input = input.trim();
        if let Some(place) = Self::from_uri(input) {
            return Some(place);
        }
        if input.starts_with("https://") || input.starts_with("http://") {
            return from_link(input);
        }
        from_words(input)
    }

    /// How many metres `other` is away.
    pub fn distance(&self, other: &Location) -> f64 {
        const EARTH: f64 = 6_371_000.;
        let (from, to) = (self.latitude.to_radians(), other.latitude.to_radians());
        let north = (to - from) / 2.;
        let east = (other.longitude - self.longitude).to_radians() / 2.;
        let part = north.sin().powi(2) + from.cos() * to.cos() * east.sin().powi(2);
        2. * EARTH * part.min(1.).sqrt().asin()
    }

    /// The `geo:` address of the place.
    pub fn uri(&self) -> String {
        let mut uri = format!("geo:{},{}", degrees(self.latitude), degrees(self.longitude));
        if let Some(accuracy) = self.accuracy {
            uri.push_str(&format!(";u={}", accuracy.ceil()));
        }
        uri
    }

    /// The place on OpenStreetMap, to open in the browser.
    pub fn map_link(&self) -> String {
        let (lat, lon) = (degrees(self.latitude), degrees(self.longitude));
        format!("https://www.openstreetmap.org/?mlat={lat}&mlon={lon}#map=16/{lat}/{lon}")
    }

    /// The coordinates, for people.
    pub fn coordinates(&self) -> String {
        let side = |value: f64, positive, negative| {
            let side = if value < 0. { negative } else { positive };
            format!("{:.5}° {side}", value.abs())
        };
        format!(
            "{}, {}",
            side(self.latitude, "N", "S"),
            side(self.longitude, "E", "W")
        )
    }

    /// One line for conversation lists and reply quotes.
    pub fn preview(&self) -> String {
        match (&self.description, self.live_until) {
            (Some(description), _) => format!("Location: {description}"),
            (None, Some(_)) => "Live location".to_owned(),
            (None, None) => "Location".to_owned(),
        }
    }
}

/// Degrees to about ten centimetres, without zeros at the end.
fn degrees(value: f64) -> String {
    let text = format!("{value:.6}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    match text {
        "-0" => "0".to_owned(),
        text => text.to_owned(),
    }
}

/// `52.5,13.4`, and perhaps an altitude or a zoom level after.
fn pair(text: &str) -> Option<Location> {
    let mut numbers = text.split(',').map(|n| n.trim().parse::<f64>().ok());
    Location::new(numbers.next()??, numbers.next()??)
}

/// The value of `name` in the query part of an address.
fn parameter<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|part| part.split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

/// The place a link to a map shows.
fn from_link(link: &str) -> Option<Location> {
    let link = link.replace("%2C", ",").replace("%2c", ",");
    let (link, fragment) = link.split_once('#').unwrap_or((&link, ""));
    let (path, query) = link.split_once('?').unwrap_or((link, ""));
    // OpenStreetMap: a marker, else the middle of the map.
    let marker = || {
        let number = |name| parameter(query, name)?.parse().ok();
        Location::new(number("mlat")?, number("mlon")?)
    };
    let middle = || {
        let mut parts = parameter(fragment, "map")?.split('/').skip(1);
        Location::new(parts.next()?.parse().ok()?, parts.next()?.parse().ok()?)
    };
    // Google Maps and Apple Maps.
    let asked = || {
        ["q", "query", "ll", "center", "coordinate"]
            .into_iter()
            .find_map(|name| pair(parameter(query, name)?))
    };
    let at = || pair(path.split_once("/@")?.1);
    marker().or_else(asked).or_else(at).or_else(middle)
}

/// Coordinates as people write them: two numbers, perhaps with degree
/// signs and the letters of the compass.
fn from_words(text: &str) -> Option<Location> {
    let mut numbers = Vec::new();
    let mut letters = Vec::new();
    let mut word = String::new();
    // A comma parts the numbers; there are none within them.
    for c in text.chars().chain([' ']) {
        if c.is_ascii_digit() || matches!(c, '.' | '-' | '+') {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            numbers.push(word.parse::<f64>().ok()?);
            word.clear();
        }
        match c.to_ascii_uppercase() {
            letter @ ('N' | 'S' | 'E' | 'W') => letters.push(letter),
            ' ' | ',' | ';' | '°' => {}
            _ => return None,
        }
    }
    let [first, second] = numbers[..] else {
        return None;
    };
    match letters[..] {
        [] => Location::new(first, second),
        [ns @ ('N' | 'S'), ew @ ('E' | 'W')] => Location::new(
            if ns == 'S' { -first } else { first },
            if ew == 'W' { -second } else { second },
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(place: Option<Location>) -> Option<(f64, f64)> {
        place.map(|p| (p.latitude, p.longitude))
    }

    #[test]
    fn distances_are_in_metres() {
        let place = |lat, lon| Location::new(lat, lon).unwrap();
        // The Brandenburg Gate and the Television Tower.
        let far = place(52.5163, 13.3777).distance(&place(52.5208, 13.4094));
        assert!((2190. ..2220.).contains(&far), "{far}");
        // Across the date line.
        let near = place(0., 179.9999).distance(&place(0., -179.9999));
        assert!((22. ..23.).contains(&near), "{near}");
        assert_eq!(place(1., 2.).distance(&place(1., 2.)), 0.);
    }

    #[test]
    fn geo_addresses_read_and_write() {
        let place = Location::from_uri("geo:52.5163,13.3777;u=35").unwrap();
        assert_eq!((place.latitude, place.longitude), (52.5163, 13.3777));
        assert_eq!(place.accuracy, Some(35.));
        assert_eq!(place.uri(), "geo:52.5163,13.3777;u=35");
        assert_eq!(place.coordinates(), "52.51630° N, 13.37770° E");
        let there = |uri| at(Location::from_uri(uri));
        assert_eq!(there("GEO:-33.8,-70.6,12"), Some((-33.8, -70.6)));
        assert_eq!(there("geo:1,2;crs=wgs84;u=x"), Some((1., 2.)));
        assert_eq!(there("geo:0,0?q=48.2,16.37(Vienna)"), Some((48.2, 16.37)));
        assert_eq!(there("geo:48.2,16.37?z=12"), Some((48.2, 16.37)));
        for not in [
            "geo:1,2;crs=moon-2011",
            "geo:91,0",
            "geo:0,181",
            "geo:NaN,1",
            "geo:1",
            "geo:",
            "see geo:1,2",
            "geo:1,2 is where",
            "géo:1,2",
            "",
        ] {
            assert_eq!(Location::from_uri(not), None, "{not}");
        }
        assert_eq!(Location::new(-0.00000001, 5.).unwrap().uri(), "geo:0,5");
    }

    #[test]
    fn places_read_as_people_give_them() {
        let there = |text: &str| at(Location::from_input(text));
        for text in [
            "52.5, 13.4",
            "52.5 13.4",
            "52.5° N, 13.4° E",
            "52.5N 13.4E",
            " geo:52.5,13.4 ",
            "https://www.openstreetmap.org/?mlat=52.5&mlon=13.4#map=15/50/10",
            "https://www.openstreetmap.org/#map=15/52.5/13.4",
            "https://www.google.com/maps/@52.5,13.4,15z",
            "https://maps.google.com/?q=52.5%2C13.4",
            "https://maps.apple.com/?ll=52.5,13.4&z=5",
        ] {
            assert_eq!(there(text), Some((52.5, 13.4)), "{text}");
        }
        assert_eq!(there("33.8 S 70.6 W"), Some((-33.8, -70.6)));
        for not in [
            "Berlin",
            "52.5",
            "1 2 3",
            "52.5 E 13.4 N",
            "https://example.org/",
            "1.2.3 4",
        ] {
            assert_eq!(there(not), None, "{not}");
        }
        let place = Location::new(52.5, 13.4).unwrap();
        assert_eq!(there(&place.map_link()), Some((52.5, 13.4)));
        assert_eq!(there(&place.coordinates()), Some((52.5, 13.4)));
    }
}
