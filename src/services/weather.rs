//! The weather of the city the user picked, from Open-Meteo, fetched with `curl`. Nothing is sent
//! before a city is chosen or searched for.

use crate::date::Date;
use crate::services::system::clean;
use crate::paint::ui::Icon;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{fs, io};

const SEARCH: &str = "https://geocoding-api.open-meteo.com/v1/search";
const FORECAST: &str = "https://api.open-meteo.com/v1/forecast";
/// The most an answer may be, in bytes.
const MOST: u64 = 256 * 1024;
/// How deep an answer may nest.
const DEEP: u32 = 16;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct City {
    pub name: String,
    /// The region and country, to tell namesakes apart.
    pub place: String,
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Day {
    pub date: Date,
    pub code: u32,
    pub high: i32,
    pub low: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Forecast {
    pub temperature: i32,
    pub code: u32,
    pub daylight: bool,
    /// Today first.
    pub days: Vec<Day>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Search {
    #[default]
    Idle,
    Searching,
    Found(Vec<City>),
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Weather {
    pub city: Option<City>,
    pub forecast: Option<Forecast>,
    pub search: Search,
}

pub fn sky(code: u32) -> &'static str {
    match code {
        0 => "Clear",
        1 => "Mostly clear",
        2 => "Partly cloudy",
        3 => "Overcast",
        45 | 48 => "Fog",
        51..=57 => "Drizzle",
        61..=67 => "Rain",
        71..=77 => "Snow",
        80..=82 => "Showers",
        85 | 86 => "Snow showers",
        95..=99 => "Thunderstorm",
        _ => "Cloudy",
    }
}

pub fn icon(code: u32, daylight: bool) -> Icon {
    match code {
        0 | 1 if daylight => Icon::Sun,
        0 | 1 => Icon::Moon,
        45 | 48 => Icon::Fog,
        51..=67 | 80..=82 => Icon::Rain,
        71..=77 | 85 | 86 => Icon::Snow,
        95..=99 => Icon::Storm,
        _ => Icon::Cloud,
    }
}

/// Whether the locale measures as the US does.
pub fn fahrenheit(locale: &str) -> bool {
    locale.split(['.', '@']).next().is_some_and(|l| l.ends_with("_US"))
}

pub fn measurement_locale() -> String {
    ["LC_ALL", "LC_MEASUREMENT", "LANG"].iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty())).unwrap_or_default()
}

enum Json {
    Null,
    Bool,
    Number(f64),
    Text(String),
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn parse(text: &str) -> Option<Json> {
        let mut parser = Parser(text);
        let value = parser.value(DEEP)?;
        parser.space();
        parser.0.is_empty().then_some(value)
    }

    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn list(&self) -> Option<&[Json]> {
        match self {
            Json::List(all) => Some(all),
            _ => None,
        }
    }

    fn number(&self) -> Option<f64> {
        match *self {
            Json::Number(n) => Some(n),
            _ => None,
        }
    }

    fn text(&self) -> Option<&str> {
        match self {
            Json::Text(text) => Some(text),
            _ => None,
        }
    }
}

/// What is left to read.
struct Parser<'a>(&'a str);

impl Parser<'_> {
    fn space(&mut self) {
        self.0 = self.0.trim_start_matches([' ', '\t', '\r', '\n']);
    }

    fn eat(&mut self, what: &str) -> bool {
        self.space();
        let rest = self.0.strip_prefix(what);
        self.0 = rest.unwrap_or(self.0);
        rest.is_some()
    }

    fn value(&mut self, depth: u32) -> Option<Json> {
        let depth = depth.checked_sub(1)?;
        if self.eat("{") {
            let mut entries = Vec::new();
            while !self.eat("}") {
                if !entries.is_empty() && !self.eat(",") || !self.eat("\"") {
                    return None;
                }
                let key = self.string()?;
                if !self.eat(":") {
                    return None;
                }
                entries.push((key, self.value(depth)?));
            }
            Some(Json::Object(entries))
        } else if self.eat("[") {
            let mut all = Vec::new();
            while !self.eat("]") {
                if !all.is_empty() && !self.eat(",") {
                    return None;
                }
                all.push(self.value(depth)?);
            }
            Some(Json::List(all))
        } else if self.eat("\"") {
            self.string().map(Json::Text)
        } else if self.eat("null") {
            Some(Json::Null)
        } else if self.eat("true") || self.eat("false") {
            Some(Json::Bool)
        } else {
            let end = self.0.find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E')).unwrap_or(self.0.len());
            let (number, rest) = self.0.split_at(end);
            self.0 = rest;
            number.parse().ok().filter(|n: &f64| n.is_finite()).map(Json::Number)
        }
    }

    fn character(&mut self) -> Option<char> {
        let c = self.0.chars().next()?;
        self.0 = &self.0[c.len_utf8()..];
        Some(c)
    }

    fn hex(&mut self) -> Option<u32> {
        let digits = self.0.get(..4).filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()))?;
        self.0 = &self.0[4..];
        u32::from_str_radix(digits, 16).ok()
    }

    /// The rest of a string, after its quote.
    fn string(&mut self) -> Option<String> {
        let mut out = String::new();
        loop {
            match self.character()? {
                '"' => return Some(out),
                '\\' => out.push(match self.character()? {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'u' => {
                        let mut code = self.hex()?;
                        if (0xd800..0xdc00).contains(&code) {
                            self.0 = self.0.strip_prefix("\\u")?;
                            let low = self.hex()?.checked_sub(0xdc00).filter(|&l| l < 0x400)?;
                            code = 0x10000 + ((code - 0xd800) << 10) + low;
                        }
                        char::from_u32(code)?
                    }
                    c @ ('"' | '\\' | '/') => c,
                    _ => return None,
                }),
                c if c < ' ' => return None,
                c => out.push(c),
            }
        }
    }
}

fn degrees(value: &Json) -> Option<i32> {
    value.number().filter(|n| n.abs() < 200.0).map(|n| n.round() as i32)
}

fn code(value: &Json) -> Option<u32> {
    value.number().filter(|n| (0.0..1000.0).contains(n)).map(|n| n as u32)
}

pub fn parse_forecast(text: &str) -> Option<Forecast> {
    let all = Json::parse(text)?;
    let now = all.get("current")?;
    let daily = all.get("daily")?;
    let column = |key: &str| daily.get(key).and_then(Json::list);
    let (dates, codes) = (column("time")?, column("weather_code")?);
    let (highs, lows) = (column("temperature_2m_max")?, column("temperature_2m_min")?);
    let days = dates.iter().zip(codes).zip(highs.iter().zip(lows)).take(6).map(|((date, sky), (high, low))| {
        Some(Day { date: Date::parse(date.text()?)?, code: code(sky)?, high: degrees(high)?, low: degrees(low)? })
    });
    Some(Forecast {
        temperature: degrees(now.get("temperature_2m")?)?,
        code: code(now.get("weather_code")?)?,
        daylight: now.get("is_day").and_then(Json::number) != Some(0.0),
        days: days.collect::<Option<_>>()?,
    })
}

fn city(name: &str, place: &str, latitude: f64, longitude: f64) -> Option<City> {
    let (name, place) = (clean(name, 40), clean(place, 60));
    let there = (-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude);
    (there && !name.is_empty()).then_some(City { name, place, latitude, longitude })
}

/// The answer of a search; `None` when it is not one.
pub fn parse_cities(text: &str) -> Option<Vec<City>> {
    let all = Json::parse(text)?;
    let Json::Object(_) = all else { return None };
    // Without a match there is no list at all.
    let results = all.get("results").and_then(Json::list).unwrap_or_default();
    let found = results.iter().filter_map(|r| {
        let word = |key: &str| r.get(key).and_then(Json::text).unwrap_or_default();
        let place: Vec<&str> = [word("admin1"), word("country")].into_iter().filter(|w| !w.is_empty()).collect();
        city(word("name"), &place.join(", "), r.get("latitude")?.number()?, r.get("longitude")?.number()?)
    });
    Some(found.take(5).collect())
}

/// `smooth-linux/weather` in the config directory.
pub fn path() -> Option<PathBuf> {
    Some(crate::paint::theme::config_dir()?.join("smooth-linux/weather"))
}

/// The city kept: its name, latitude and longitude, a line each.
pub fn read_city(path: &Path) -> Option<City> {
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    city(lines.next()?, "", lines.next()?.parse().ok()?, lines.next()?.parse().ok()?)
}

pub fn write_city(path: &Path, city: &City) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, format!("{}\n{}\n{}\n", city.name, city.latitude, city.longitude))?;
    fs::rename(temporary, path)
}

/// GET `url` with these `name=value` parameters, which curl encodes. https only, in bounded time
/// and size, and without the user's curlrc.
fn get(url: &str, parameters: &[String]) -> Option<String> {
    let mut command = Command::new("curl");
    // `-q` only counts as the first argument.
    command.args(["-q", "--silent", "--fail", "--proto", "=https", "--max-time", "15", "--max-filesize", "262144", "--get"]);
    for parameter in parameters {
        command.arg("--data-urlencode").arg(parameter);
    }
    let mut child = command.arg(url).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut text = Vec::new();
    let read = child.stdout.take()?.take(MOST + 1).read_to_end(&mut text);
    let success = child.wait().is_ok_and(|status| status.success());
    (read.is_ok() && success && text.len() as u64 <= MOST).then(|| String::from_utf8(text).ok()).flatten()
}

pub fn search(query: &str) -> Option<Vec<City>> {
    parse_cities(&get(SEARCH, &[format!("name={query}"), "count=5".into()])?)
}

pub fn fetch(city: &City) -> Option<Forecast> {
    let unit = if fahrenheit(&measurement_locale()) { "fahrenheit" } else { "celsius" };
    let parameters = [
        format!("latitude={}", city.latitude),
        format!("longitude={}", city.longitude),
        "current=temperature_2m,weather_code,is_day".into(),
        "daily=weather_code,temperature_2m_max,temperature_2m_min".into(),
        "timezone=auto".into(),
        "forecast_days=6".into(),
        format!("temperature_unit={unit}"),
    ];
    parse_forecast(&get(FORECAST, &parameters)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = r#"{"latitude":1.5,"current":{"temperature_2m":-0.6,"weather_code":61,"is_day":0},
        "daily":{"time":["2026-12-31","2027-01-01"],"weather_code":[0,95],"temperature_2m_max":[3.4,5],"temperature_2m_min":[-2,1e0]}}"#;

    #[test]
    fn reads_a_forecast_and_refuses_a_broken_one() {
        let forecast = parse_forecast(ANSWER).unwrap();
        assert_eq!((forecast.temperature, forecast.code, forecast.daylight), (-1, 61, false));
        assert_eq!(forecast.days[1], Day { date: Date::new(2027, 1, 1), code: 95, high: 5, low: 1 });
        for end in 0..ANSWER.len() {
            assert_eq!(parse_forecast(&ANSWER[..end]), None, "cut at {end}");
        }
        for broken in ["null", "[]", "{}", "{\"current\":1}", &ANSWER.replace("-0.6", "\"warm\""), &ANSWER.replace("2027-01-01", "soon"), &format!("{ANSWER}x")] {
            assert_eq!(parse_forecast(broken), None, "{broken}");
        }
        assert!(Json::parse(&"[".repeat(100_000)).is_none(), "too deep");
        assert!(Json::parse(&format!("{}{}", "[".repeat(8), "]".repeat(8))).is_some());
        for bad in ["\"\\ud800\"", "\"\\q\"", "1.2.3", "[1,]", "{\"a\" 1}", "\"\u{1}\""] {
            assert!(Json::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn reads_the_cities_found() {
        let answer = r#"{"results":[{"name":"S\u00e3o \ud83c\udf0d\u202e","admin1":"SP","country":"Brazil","latitude":-23.5,"longitude":-46.6},{"name":"Far","latitude":99,"longitude":0}]}"#;
        let found = parse_cities(answer).unwrap();
        assert_eq!(found, [City { name: "São 🌍".into(), place: "SP, Brazil".into(), latitude: -23.5, longitude: -46.6 }]);
        assert_eq!(parse_cities("{\"generationtime_ms\":0.1}"), Some(Vec::new()));
        assert_eq!(parse_cities("<html>"), None);
    }

    #[test]
    fn the_city_file_round_trips() {
        let dir = crate::launcher::pins::scratch("weather");
        let path = dir.join("smooth-linux/weather");
        assert_eq!(read_city(&path), None);
        let city = City { name: "Lima".into(), place: String::new(), latitude: -12.04318, longitude: -77.02824 };
        write_city(&path, &city).unwrap();
        assert_eq!(read_city(&path), Some(city));
        assert!(!path.with_extension("tmp").exists());
        fs::write(&path, "Lima\nx\n0\n").unwrap();
        assert_eq!(read_city(&path), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn every_sky_has_words_and_an_icon() {
        let all = [(0, "Clear", Icon::Sun), (3, "Overcast", Icon::Cloud), (48, "Fog", Icon::Fog), (55, "Drizzle", Icon::Rain), (63, "Rain", Icon::Rain), (75, "Snow", Icon::Snow), (81, "Showers", Icon::Rain), (86, "Snow showers", Icon::Snow), (99, "Thunderstorm", Icon::Storm), (500, "Cloudy", Icon::Cloud)];
        for (code, words, shown) in all {
            assert_eq!((sky(code), icon(code, true)), (words, shown), "{code}");
        }
        assert_eq!(icon(0, false), Icon::Moon);
        assert!(fahrenheit("en_US.UTF-8") && !fahrenheit("en_GB.UTF-8") && !fahrenheit("C"));
    }
}
