//! XTB accounts from xStation 5's own export: XTB closed its API (xAPI) on 14 March 2025, so the
//! account is read from the Excel file xStation 5 writes (Historia konta → Eksport, .xlsx). Its
//! sheets hold the open positions, the closed ones and the cash operations; the open positions are
//! then valued at Yahoo Finance's prices, converted to the account's currency, so the tile follows
//! the account between exports.
//!
//! The export's layout changed over the years (English "CLOSED POSITION HISTORY" with "Symbol"
//! columns, newer "Closed Positions" with "Ticker"/"Instrument", Polish headers when xStation is in
//! Polish), so sheets are recognised by their header row, not by their names or positions.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::net::http::HttpError;
use crate::services::clock::now_ms;
use crate::services::finance_providers::{
    Cb, DAY_MS, Day, Point, Task, YahooChart, all_settled, civil_days, civil_from_days, fx_points, fx_rate, local_ms,
    market_closed, midnight, minor_unit, yahoo_chart_at,
};
use crate::services::xlsx::{Cell, Sheet};

// ---------------------------------------------------------------- the export

/// One position (a lot): what was bought or sold, when and at what price.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lot {
    /// XTB's symbol ("CDR.PL", "AAPL.US", "US500").
    pub symbol: String,
    pub name: String,
    /// "STOCK", "ETF", "CFD"… as the export names it ("" when it has no such column).
    pub category: String,
    /// A short (SELL) position.
    pub sell: bool,
    pub volume: f64,
    pub open_price: f64,
    /// Epoch ms; NaN when the export has no time.
    pub open_at: f64,
    pub close_at: Option<f64>,
    pub close_price: Option<f64>,
    /// The export's market price (open positions), in the instrument's currency.
    pub price: Option<f64>,
    /// The export's value, purchase value and profit, in the account's currency.
    pub value: Option<f64>,
    pub purchase: Option<f64>,
    pub profit: Option<f64>,
}

impl Lot {
    /// Shares, ETFs and other cash instruments: owned, so the account holds their value. CFDs
    /// (indices, currencies, commodities, stock CFDs "AAPL.US_4") only add their profit.
    pub fn owned(&self) -> bool {
        let c = norm(&self.category);
        if !c.is_empty() {
            return ["stock", "stocks", "etf", "etc", "etn", "akcj", "equity", "fund"]
                .iter()
                .any(|k| c.starts_with(k));
        }
        let (_, suffix) = split_symbol(&self.symbol);
        !self.sell && suffix.is_some_and(|s| !s.contains('_') && exchange_suffix(s).is_some())
    }

    /// Held at `t` (opened by then and not closed yet).
    fn held(&self, t: f64) -> bool {
        (self.open_at.is_nan() || self.open_at <= t) && self.close_at.is_none_or(|c| t < c)
    }

    /// What the export says the open position is worth, in the account's currency.
    fn export_value(&self) -> f64 {
        if !self.owned() {
            return self.profit.unwrap_or(0.0);
        }
        match (self.purchase, self.profit, self.value) {
            (Some(p), Some(pr), _) => p + pr,
            (_, _, Some(v)) => v,
            (Some(p), None, None) => p,
            _ => self.volume * self.price.unwrap_or(self.open_price),
        }
    }
}

/// One cash operation: a deposit, a purchase, a dividend, a tax…
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CashOp {
    pub at: f64,
    /// Signed, in the account's currency.
    pub amount: f64,
    /// The type as the export writes it ("Deposit", "Stock purchase", "Wpłata"…).
    pub kind: String,
    pub symbol: String,
    /// Money put in or taken out (deposits, withdrawals, transfers), not earned or spent.
    pub flow: bool,
}

/// An xStation 5 account export.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Export {
    /// The account number, when the file tells.
    pub account: String,
    /// The account's currency ("" when the file does not tell).
    pub currency: String,
    pub open: Vec<Lot>,
    pub closed: Vec<Lot>,
    pub cash: Vec<CashOp>,
    /// The export has a cash operations sheet.
    pub has_cash: bool,
    /// The balance the export states, when it states one.
    pub balance: Option<f64>,
    /// The file's name and when it was written (epoch ms).
    pub file: String,
    pub written: f64,
}

impl Export {
    /// The cash on the account now: the stated balance, else every operation summed.
    pub fn cash_now(&self) -> f64 {
        self.balance.unwrap_or_else(|| self.cash.iter().map(|c| c.amount).sum())
    }

    /// The cash at `t`: today's, less what came in after `t`.
    pub fn cash_at(&self, t: f64) -> f64 {
        self.cash_now() - self.cash.iter().filter(|c| c.at > t).map(|c| c.amount).sum::<f64>()
    }

    /// Money put in less money taken out, up to `t`.
    pub fn deposits_at(&self, t: f64) -> f64 {
        self.cash.iter().filter(|c| c.flow && c.at <= t).map(|c| c.amount).sum()
    }

    /// Money put in less taken out after `from` and up to `to`.
    pub fn flows_between(&self, from: f64, to: f64) -> f64 {
        self.cash
            .iter()
            .filter(|c| c.flow && c.at > from && c.at <= to)
            .map(|c| c.amount)
            .sum()
    }

    pub fn net_deposits(&self) -> Option<f64> {
        self.cash
            .iter()
            .any(|c| c.flow)
            .then(|| self.deposits_at(f64::INFINITY))
    }

    /// The first thing that happened on the account.
    pub fn first_at(&self) -> Option<f64> {
        self.cash
            .iter()
            .map(|c| c.at)
            .chain(self.open.iter().chain(&self.closed).map(|l| l.open_at))
            .filter(|t| t.is_finite())
            .reduce(f64::min)
    }

    /// Distinct instruments among the open positions.
    pub fn instruments(&self) -> usize {
        self.open
            .iter()
            .map(|l| l.symbol.as_str())
            .collect::<HashSet<_>>()
            .len()
    }
}

// ---------------------------------------------------------------- cells

/// A header or label reduced to lowercase letters and digits, Polish letters without their marks
/// ("Czas otwarcia (UTC)" → "czasotwarciautc").
pub fn norm(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .filter_map(|c| match c {
            'ą' => Some('a'),
            'ć' => Some('c'),
            'ę' => Some('e'),
            'ł' => Some('l'),
            'ń' => Some('n'),
            'ó' => Some('o'),
            'ś' => Some('s'),
            'ź' | 'ż' => Some('z'),
            '%' => Some('%'),
            c if c.is_ascii_alphanumeric() => Some(c),
            _ => None,
        })
        .collect()
}

/// A number written as text: "1 234,56", "1,234.56", "-12.5", "12,5%".
fn parse_number(t: &str) -> Option<f64> {
    let s: String = t
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '\u{a0}' | '\u{202f}' | '%'))
        .collect();
    if s.is_empty() || !s.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let s = match (s.rfind(','), s.rfind('.')) {
        (Some(c), Some(d)) if c > d => s.replace('.', "").replace(',', "."),
        (Some(_), Some(_)) => s.replace(',', ""),
        (Some(_), None) => s.replace(',', "."),
        _ => s,
    };
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn number(cell: &Cell) -> Option<f64> {
    match cell {
        Cell::Num(n) if n.is_finite() => Some(*n),
        Cell::Text(t) => parse_number(t),
        _ => None,
    }
}

/// A date and time as text: "27.11.2026 14:05:31", "27/11/2026 14:05", "2026-11-27 14:05:31",
/// "2026-11-27T14:05:31Z". Taken as UTC (the export's columns say "(UTC)").
pub fn parse_time(t: &str) -> Option<f64> {
    let t = t.trim().trim_end_matches('Z');
    let (date, time) = t.split_once([' ', 'T']).unwrap_or((t, ""));
    let parts: Vec<i64> = date
        .split(['.', '/', '-'])
        .map(|p| p.trim().parse::<i64>().ok())
        .collect::<Option<_>>()?;
    let [a, b, c] = parts[..] else { return None };
    let (y, m, d) = if a > 31 { (a, b, c) } else { (c, b, a) };
    let y = if y < 100 { y + 2000 } else { y };
    if !(1970..=2200).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let mut clock = time.trim().split(':').map(|p| p.trim().parse::<f64>().unwrap_or(0.0));
    let h = clock.next().unwrap_or(0.0);
    let min = clock.next().unwrap_or(0.0);
    let s = clock.next().unwrap_or(0.0);
    Some(civil_days(y, m - 1, d) as f64 * DAY_MS + ((h * 60.0 + min) * 60.0 + s) * 1000.0)
}

/// Excel's serial date (days since 1899-12-30) or a date written as text, as epoch ms.
fn time_of(cell: &Cell) -> Option<f64> {
    match cell {
        Cell::Num(n) if *n > 1.0 && *n < 2_958_466.0 => Some(((n - 25_569.0) * DAY_MS).round()),
        Cell::Text(t) => parse_time(t),
        _ => None,
    }
}

// ---------------------------------------------------------------- headers

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Col {
    Symbol,
    Ticker,
    Instrument,
    Category,
    Type,
    Volume,
    OpenPrice,
    OpenTime,
    ClosePrice,
    CloseTime,
    Price,
    Value,
    PurchaseValue,
    NetProfit,
    GrossProfit,
    Profit,
    Position,
    Time,
    Amount,
    Comment,
    Product,
}

/// Each column's names, normalised (English and Polish exports, old and new layouts).
const COLUMNS: &[(Col, &[&str])] = &[
    (Col::Symbol, &["symbol"]),
    (Col::Ticker, &["ticker"]),
    (
        Col::Instrument,
        &[
            "instrument",
            "instrumentposition",
            "instrumentpozycja",
            "nazwa",
            "nazwainstrumentu",
        ],
    ),
    (Col::Category, &["category", "kategoria", "klasaaktywow"]),
    (
        Col::Type,
        &["type", "typ", "rodzaj", "typoperacji", "typtransakcji", "kierunek"],
    ),
    (
        Col::Volume,
        &["volume", "wolumen", "ilosc", "liczba", "liczbaakcji", "wielkosc"],
    ),
    (Col::OpenPrice, &["openprice", "cenaotwarcia", "kursotwarcia"]),
    (Col::OpenTime, &["opentime", "czasotwarcia", "dataotwarcia"]),
    (Col::ClosePrice, &["closeprice", "cenazamkniecia", "kurszamkniecia"]),
    (Col::CloseTime, &["closetime", "czaszamkniecia", "datazamkniecia"]),
    (
        Col::Price,
        &[
            "currentprice",
            "marketprice",
            "cenabiezaca",
            "cenarynkowa",
            "aktualnacena",
            "cenaaktualna",
            "kursbiezacy",
            "kursaktualny",
        ],
    ),
    (
        Col::Value,
        &["value", "wartosc", "marketvalue", "wartoscrynkowa", "wartoscpozycji"],
    ),
    (
        Col::PurchaseValue,
        &["purchasevalue", "wartosczakupu", "wartoscnabycia"],
    ),
    (Col::NetProfit, &["netprofit", "zysknetto", "wyniknetto"]),
    (
        Col::GrossProfit,
        &["grossprofit", "grosspl", "zyskbrutto", "wynikbrutto"],
    ),
    (
        Col::Profit,
        &["profit", "profitloss", "pl", "zysk", "zyskstrata", "wynik"],
    ),
    (
        Col::Position,
        &["position", "positionid", "pozycja", "idpozycji", "numerpozycji"],
    ),
    (Col::Time, &["time", "czas", "data", "dataoperacji", "czasoperacji"]),
    (Col::Amount, &["amount", "kwota", "kwotaoperacji"]),
    (Col::Comment, &["comment", "komentarz", "opis"]),
    (Col::Product, &["product", "produkt"]),
];

/// The column a header cell names: its exact name, else the longest name it starts with
/// ("opentimeutc" is OpenTime). Percent columns ("Net Profit %") are none.
fn column_named(header: &str) -> Option<Col> {
    let n = norm(header);
    if n.is_empty() || n.contains('%') {
        return None;
    }
    let exact = COLUMNS.iter().find(|(_, names)| names.contains(&n.as_str()));
    if let Some((col, _)) = exact {
        return Some(*col);
    }
    COLUMNS
        .iter()
        .flat_map(|(col, names)| names.iter().map(move |name| (*col, *name)))
        .filter(|(_, name)| name.len() >= 4 && n.starts_with(name))
        .max_by_key(|(_, name)| name.len())
        .map(|(col, _)| col)
}

struct Header {
    row: usize,
    cols: HashMap<Col, usize>,
}

impl Header {
    fn has(&self, c: Col) -> bool {
        self.cols.contains_key(&c)
    }
}

/// The row of the sheet's table header: the one naming the most known columns (four at least)
/// within the first 40 rows.
fn find_header(sheet: &Sheet) -> Option<Header> {
    let mut best: Option<Header> = None;
    for (r, row) in sheet.rows.iter().enumerate().take(40) {
        let mut cols = HashMap::new();
        for (i, cell) in row.iter().enumerate() {
            if let Cell::Text(t) = cell
                && let Some(c) = column_named(t)
            {
                cols.entry(c).or_insert(i);
            }
        }
        if cols.len() >= 4 && best.as_ref().is_none_or(|b| cols.len() > b.cols.len()) {
            best = Some(Header { row: r, cols });
        }
    }
    best
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Open,
    Closed,
    Cash,
}

fn role_of(sheet: &Sheet, h: &Header) -> Option<Role> {
    let name = norm(&sheet.name);
    // Pending orders look like open positions: never read them as such.
    if ["pending", "oczekuj", "order", "zlecen"]
        .iter()
        .any(|k| name.contains(k))
    {
        return None;
    }
    if h.has(Col::Amount) && h.has(Col::Type) && !h.has(Col::OpenPrice) {
        return Some(Role::Cash);
    }
    if !h.has(Col::OpenPrice) || !h.has(Col::Volume) {
        return None;
    }
    if h.has(Col::CloseTime) || h.has(Col::ClosePrice) {
        return Some(Role::Closed);
    }
    Some(Role::Open)
}

// ---------------------------------------------------------------- rows

struct RowReader<'a> {
    sheet: &'a Sheet,
    h: &'a Header,
    r: usize,
}

impl RowReader<'_> {
    fn cell(&self, c: Col) -> &Cell {
        self.h
            .cols
            .get(&c)
            .map_or(&Cell::Empty, |&i| self.sheet.cell(self.r, i))
    }
    fn text(&self, c: Col) -> String {
        match self.cell(c) {
            Cell::Text(t) => t.trim().to_string(),
            _ => String::new(),
        }
    }
    fn num(&self, c: Col) -> Option<f64> {
        number(self.cell(c))
    }
    fn time(&self, c: Col) -> Option<f64> {
        time_of(self.cell(c))
    }
}

/// BUY / SELL in either language; None for anything else (a summary row).
fn side(t: &str) -> Option<bool> {
    match norm(t).as_str() {
        "buy" | "kupno" | "kup" | "long" | "buylimit" | "buystop" => Some(false),
        "sell" | "sprzedaz" | "sprzedaj" | "short" | "selllimit" | "sellstop" => Some(true),
        _ => None,
    }
}

/// A symbol-like text ("CDR.PL", "AAPL.US", "EURUSD"): one word, no spaces.
fn symbol_like(t: &str) -> bool {
    !t.is_empty() && !t.contains(' ') && t.chars().any(|c| c.is_ascii_alphabetic()) && parse_number(t).is_none()
}

fn lots(sheet: &Sheet, h: &Header, closed: bool) -> Vec<Lot> {
    let mut out = Vec::new();
    // The newer layout heads each instrument with a summary row (its name, ticker and category)
    // above its positions, whose own cells may leave those empty.
    let (mut symbol, mut name, mut category) = (String::new(), String::new(), String::new());
    for r in h.row + 1..sheet.rows.len() {
        let row = RowReader { sheet, h, r };
        let own_symbol = {
            let t = row.text(Col::Ticker);
            if t.is_empty() { row.text(Col::Symbol) } else { t }
        };
        let own_name = row.text(Col::Instrument);
        let own_category = row.text(Col::Category);
        let Some(sell) = side(&row.text(Col::Type)) else {
            if !own_symbol.is_empty() {
                symbol = own_symbol;
            } else if symbol_like(&own_name) && !h.has(Col::Ticker) && !h.has(Col::Symbol) {
                symbol = own_name.clone();
            }
            if !own_name.is_empty() && parse_number(&own_name).is_none() {
                name = own_name;
            }
            if !own_category.is_empty() {
                category = own_category;
            }
            continue;
        };
        let sym = if own_symbol.is_empty() {
            symbol.clone()
        } else {
            own_symbol
        };
        let Some(volume) = row.num(Col::Volume).filter(|v| *v > 0.0) else {
            continue;
        };
        if sym.is_empty() {
            continue;
        }
        let close_at = row.time(Col::CloseTime);
        if closed && close_at.is_none() {
            continue;
        }
        let lot_name = if !own_name.is_empty() && parse_number(&own_name).is_none() {
            own_name
        } else {
            name.clone()
        };
        out.push(Lot {
            symbol: sym.to_uppercase(),
            name: lot_name,
            category: if own_category.is_empty() {
                category.clone()
            } else {
                own_category
            },
            sell,
            volume,
            open_price: row.num(Col::OpenPrice).unwrap_or(f64::NAN),
            open_at: row.time(Col::OpenTime).unwrap_or(f64::NAN),
            close_at: if closed { close_at } else { None },
            close_price: if closed { row.num(Col::ClosePrice) } else { None },
            price: row.num(Col::Price),
            value: row.num(Col::Value),
            purchase: row.num(Col::PurchaseValue),
            profit: row
                .num(Col::NetProfit)
                .or_else(|| row.num(Col::GrossProfit))
                .or_else(|| row.num(Col::Profit)),
        });
    }
    out
}

/// Deposits, withdrawals and transfers: money moved, not earned.
fn is_flow(kind: &str) -> bool {
    let k = norm(kind);
    [
        "deposit",
        "withdraw",
        "transfer",
        "wplat",
        "wyplat",
        "przelew",
        "przeniesien",
        "subaccount",
        "subkont",
        "zasilen",
    ]
    .iter()
    .any(|w| k.contains(w))
}

fn cash_ops(sheet: &Sheet, h: &Header) -> Vec<CashOp> {
    let mut out = Vec::new();
    for r in h.row + 1..sheet.rows.len() {
        let row = RowReader { sheet, h, r };
        let kind = row.text(Col::Type);
        if kind.is_empty() || matches!(norm(&kind).as_str(), "total" | "suma" | "razem" | "sum") {
            continue;
        }
        let (Some(at), Some(amount)) = (row.time(Col::Time), row.num(Col::Amount)) else {
            continue;
        };
        let symbol = {
            let t = row.text(Col::Ticker);
            if t.is_empty() { row.text(Col::Symbol) } else { t }
        };
        out.push(CashOp {
            at,
            amount,
            flow: is_flow(&kind),
            kind,
            symbol: symbol.to_uppercase(),
        });
    }
    out.sort_by(|a, b| a.at.total_cmp(&b.at));
    out
}

/// What the rows above a table (or a small table of its own) say about the account: its number,
/// currency and balance. A label's value is the next cell on its right or the cell under it,
/// whichever looks like one (labels in a row with their values in the row below are common).
#[derive(Default)]
struct Meta {
    account: Option<String>,
    currency: Option<String>,
    balance: Option<f64>,
}

fn label_of(cell: &Cell) -> Option<&'static str> {
    let Cell::Text(t) = cell else { return None };
    match norm(t).as_str() {
        "account" | "accountnumber" | "accountno" | "numerkonta" | "konto" | "nrkonta" | "rachunek"
        | "numerrachunku" | "login" => Some("account"),
        "currency" | "waluta" | "walutakonta" | "accountcurrency" => Some("currency"),
        "balance" | "saldo" | "accountbalance" => Some("balance"),
        _ => None,
    }
}

fn currency_code(t: &str) -> Option<String> {
    let t = t.trim();
    (t.len() == 3 && t.bytes().all(|b| b.is_ascii_alphabetic())).then(|| t.to_uppercase())
}

fn read_meta(sheet: &Sheet, until: usize, meta: &mut Meta) {
    for r in 0..until.min(sheet.rows.len()) {
        for (c, cell) in sheet.rows[r].iter().enumerate() {
            let Some(label) = label_of(cell) else { continue };
            let right = sheet.rows[r][c + 1..].iter().find(|v| !v.is_empty());
            let candidates = right.into_iter().chain(std::iter::once(sheet.cell(r + 1, c)));
            match label {
                "account" if meta.account.is_none() => {
                    meta.account = candidates
                        .map(|v| match v {
                            Cell::Num(n) => format!("{}", *n as i64),
                            other => other.text(),
                        })
                        .find(|t| t.len() <= 20 && t.chars().filter(char::is_ascii_digit).count() >= 4)
                }
                "currency" if meta.currency.is_none() => {
                    meta.currency = candidates.filter_map(|v| currency_code(&v.text())).next()
                }
                "balance" if meta.balance.is_none() => meta.balance = candidates.filter_map(number).next(),
                _ => {}
            }
        }
    }
}

/// What the file's name says: "account_2675791_en_xlsx_2005-12-31_2025-12-22.xlsx",
/// "account_ike_52537140_…", "PLN_1234567_2025-01-01_2025-12-31.xlsx".
fn from_file_name(name: &str) -> (Option<String>, Option<String>) {
    let stem = name.rsplit(['\\', '/']).next().unwrap_or(name);
    let stem = stem
        .strip_suffix(".xlsx")
        .or_else(|| stem.strip_suffix(".XLSX"))
        .unwrap_or(stem);
    let parts: Vec<&str> = stem.split('_').collect();
    let number = parts
        .iter()
        .find(|p| p.len() >= 5 && p.len() <= 10 && p.bytes().all(|b| b.is_ascii_digit()))
        .map(|n| {
            let sub = parts
                .iter()
                .find(|p| matches!(p.to_lowercase().as_str(), "ike" | "ikze"))
                .map(|p| format!("{} ", p.to_uppercase()));
            format!("{}{n}", sub.unwrap_or_default())
        });
    let currency = parts
        .first()
        .and_then(|p| currency_code(p))
        .filter(|c| c != "IKE" && c.chars().all(|c| c.is_ascii_uppercase()));
    (number, currency)
}

/// Reads an xStation 5 export (`file_name` gives its name for the account number and currency).
pub fn parse_export(sheets: &[Sheet], file_name: &str) -> Result<Export, String> {
    let mut export = Export {
        file: file_name.rsplit(['\\', '/']).next().unwrap_or(file_name).to_string(),
        ..Default::default()
    };
    let mut meta = Meta::default();
    let mut found = false;
    for sheet in sheets {
        let header = find_header(sheet);
        read_meta(sheet, header.as_ref().map_or(20, |h| h.row), &mut meta);
        let Some(h) = header else { continue };
        match role_of(sheet, &h) {
            Some(Role::Open) => {
                export.open.extend(lots(sheet, &h, false));
                found = true;
            }
            Some(Role::Closed) => {
                export.closed.extend(lots(sheet, &h, true));
                found = true;
            }
            Some(Role::Cash) => {
                export.cash.extend(cash_ops(sheet, &h));
                export.has_cash = true;
                found = true;
            }
            None => {}
        }
    }
    if !found {
        return Err("to nie jest eksport historii konta z xStation 5".into());
    }
    export.cash.sort_by(|a, b| a.at.total_cmp(&b.at));
    let (number, currency) = from_file_name(file_name);
    export.account = meta.account.or(number).unwrap_or_default();
    export.currency = meta.currency.or(currency).unwrap_or_default();
    export.balance = meta.balance;
    Ok(export)
}

/// Reads the export at `path` (on a worker: the file is read whole).
pub fn read_export(path: &Path) -> Result<Export, String> {
    let sheets = crate::services::xlsx::read(path)?;
    let mut export = parse_export(&sheets, &path.to_string_lossy())?;
    export.written = modified_ms(path).unwrap_or(f64::NAN);
    Ok(export)
}

// ---------------------------------------------------------------- finding the file

fn modified_ms(path: &Path) -> Option<f64> {
    let m = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(m.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as f64)
}

/// A name xStation 5 gives its exports ("account_…xlsx", "PLN_1234567_…xlsx").
pub fn export_name(name: &str) -> bool {
    let n = name.to_lowercase();
    if !n.ends_with(".xlsx") || n.starts_with("~$") {
        return false;
    }
    if n.starts_with("account_") {
        return true;
    }
    let parts: Vec<&str> = n.trim_end_matches(".xlsx").split('_').collect();
    parts.len() >= 2
        && (currency_code(parts[0]).is_some() || matches!(parts[0], "ike" | "ikze"))
        && parts[1].len() >= 5
        && parts[1].bytes().all(|b| b.is_ascii_digit())
}

/// The file to read and when it changed: `file` itself, or (`newest`) the newest export in its
/// folder; with no file, the newest export in `fallback_dir` (Downloads).
pub fn find_export(file: &str, newest: bool, fallback_dir: &str) -> Option<(PathBuf, f64)> {
    let file = file.trim().trim_matches('"');
    let chosen = (!file.is_empty()).then(|| PathBuf::from(file));
    let dir = match &chosen {
        Some(p) if newest => p.parent().map(Path::to_path_buf),
        Some(_) => None,
        None if !fallback_dir.is_empty() => Some(PathBuf::from(fallback_dir)),
        None => None,
    };
    let mut best: Option<(PathBuf, f64)> = chosen.as_ref().and_then(|p| modified_ms(p).map(|m| (p.clone(), m)));
    if let Some(dir) = dir
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !export_name(&name) {
                continue;
            }
            // Only exports of the same account as the chosen file (same name up to the dates).
            if let Some(p) = &chosen
                && !same_account(&p.to_string_lossy(), &name)
            {
                continue;
            }
            let path = e.path();
            if let Some(m) = modified_ms(&path)
                && best.as_ref().is_none_or(|(_, b)| m > *b)
            {
                best = Some((path, m));
            }
        }
    }
    best
}

/// Two export names of the same account: the same prefix up to the first date.
fn same_account(a: &str, b: &str) -> bool {
    let key = |n: &str| {
        let n = n.rsplit(['\\', '/']).next().unwrap_or(n).to_lowercase();
        n.split('_')
            .take_while(|p| !(p.len() == 10 && p.as_bytes()[4] == b'-'))
            .filter(|p| *p != "en" && *p != "pl" && *p != "xlsx")
            .collect::<Vec<_>>()
            .join("_")
    };
    export_name(a.rsplit(['\\', '/']).next().unwrap_or(a)) && key(a) == key(b)
}

// ---------------------------------------------------------------- symbols

fn split_symbol(symbol: &str) -> (&str, Option<&str>) {
    match symbol.rsplit_once('.') {
        Some((base, suffix)) if !base.is_empty() => (base, Some(suffix)),
        _ => (symbol, None),
    }
}

/// XTB's market suffix as Yahoo's ("PL" → ".WA"); "" for US markets (no suffix on Yahoo).
fn exchange_suffix(suffix: &str) -> Option<&'static str> {
    Some(match suffix.to_uppercase().as_str() {
        "US" => "",
        "PL" => ".WA",
        "DE" => ".DE",
        "UK" => ".L",
        "NL" => ".AS",
        "FR" => ".PA",
        "ES" => ".MC",
        "IT" => ".MI",
        "BE" => ".BR",
        "PT" => ".LS",
        "CH" => ".SW",
        "DK" => ".CO",
        "SE" => ".ST",
        "NO" => ".OL",
        "FI" => ".HE",
        "CZ" => ".PR",
        "AT" => ".VI",
        "IE" => ".IR",
        _ => return None,
    })
}

/// "BRKB.US=BRK-B; XYZ.PL=XYZ.WA" as a map (keys upper case).
pub fn parse_overrides(text: &str) -> HashMap<String, String> {
    text.split([';', ',', '\n'])
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            let (k, v) = (k.trim().to_uppercase(), v.trim().to_uppercase());
            (!k.is_empty() && !v.is_empty()).then_some((k, v))
        })
        .collect()
}

/// The Yahoo Finance ticker of an XTB symbol: "CDR.PL" → "CDR.WA", "AAPL.US" → "AAPL",
/// "VUAA.UK" → "VUAA.L"; None for CFDs and markets Yahoo is not asked about.
pub fn yahoo_ticker(symbol: &str, overrides: &HashMap<String, String>) -> Option<String> {
    let s = symbol.trim().to_uppercase();
    if let Some(t) = overrides.get(&s) {
        return Some(t.clone());
    }
    let (base, suffix) = split_symbol(&s);
    let suffix = suffix?;
    if suffix.contains('_') {
        return None;
    }
    let yahoo = exchange_suffix(suffix)?;
    let base = if yahoo.is_empty() {
        base.replace('.', "-")
    } else {
        base.to_string()
    };
    Some(format!("{base}{yahoo}"))
}

// ---------------------------------------------------------------- valuation

/// One instrument's prices from Yahoo, with what turns them into the account's currency.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Priced {
    pub currency: String,
    /// The latest price and the previous session's close, in Yahoo's unit (pence for "GBp").
    pub price: f64,
    pub prev: Option<f64>,
    /// Today's multiplier from Yahoo's unit to the account's currency.
    pub unit: f64,
    /// Prices over the range, and the multiplier over it (empty: `unit` throughout).
    pub points: Vec<Point>,
    pub rates: Vec<Point>,
    pub closed: bool,
}

/// The last value at or before `t` (None before the first).
fn at_or_before(points: &[Point], t: f64) -> Option<f64> {
    let i = points.partition_point(|p| p.at <= t);
    (i > 0).then(|| points[i - 1].v)
}

impl Priced {
    fn rate_at(&self, t: f64) -> f64 {
        at_or_before(&self.rates, t)
            .or_else(|| self.rates.first().map(|p| p.v))
            .unwrap_or(self.unit)
    }
}

/// An instrument's move today, in the account's currency.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mover {
    pub symbol: String,
    pub change: f64,
    pub percent: f64,
}

/// The account now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Valuation {
    pub currency: String,
    /// Cash plus the open positions.
    pub equity: f64,
    /// The same at the previous sessions' closes.
    pub prev_equity: f64,
    pub cash: f64,
    pub positions: f64,
    /// Open positions' profit against what they cost.
    pub open_profit: f64,
    pub deposits: Option<f64>,
    pub count: usize,
    pub instruments: usize,
    /// Symbols without a price from Yahoo: counted at the export's value.
    pub unpriced: Vec<String>,
    /// Today's biggest moves, largest first.
    pub movers: Vec<Mover>,
    /// Every priced market is outside its session.
    pub closed: bool,
    pub as_of: f64,
}

impl Valuation {
    pub fn day_change(&self) -> f64 {
        self.equity - self.prev_equity
    }
    pub fn day_percent(&self) -> f64 {
        if self.prev_equity.abs() > f64::EPSILON {
            self.day_change() / self.prev_equity.abs() * 100.0
        } else {
            0.0
        }
    }
    /// Value less money put in.
    pub fn total_profit(&self) -> Option<f64> {
        self.deposits.map(|d| self.equity - d)
    }
    pub fn total_percent(&self) -> Option<f64> {
        self.deposits
            .filter(|d| *d > 0.0)
            .map(|d| (self.equity - d) / d * 100.0)
    }
}

/// The ticker each symbol is priced by (None: not priced).
pub type Tickers = HashMap<String, Option<String>>;

pub fn tickers_of(export: &Export, overrides: &HashMap<String, String>) -> Tickers {
    export
        .open
        .iter()
        .chain(&export.closed)
        .map(|l| {
            let t = if l.owned() {
                yahoo_ticker(&l.symbol, overrides)
            } else {
                None
            };
            (l.symbol.clone(), t)
        })
        .collect()
}

/// The account valued at `priced` (by Yahoo ticker); positions without a price count at the export's value.
pub fn valuation(export: &Export, tickers: &Tickers, priced: &HashMap<String, Priced>, currency: &str) -> Valuation {
    let cash = export.cash_now();
    let mut positions = 0.0;
    let mut prev_positions = 0.0;
    let mut open_profit = 0.0;
    let mut unpriced: Vec<String> = Vec::new();
    let mut moves: HashMap<String, (f64, f64)> = HashMap::new();
    let mut closed = true;
    let mut any_priced = false;
    for lot in &export.open {
        let p = tickers
            .get(&lot.symbol)
            .and_then(|t| t.as_ref())
            .and_then(|t| priced.get(t));
        match p {
            Some(p) if lot.owned() => {
                let now = lot.volume * p.price * p.unit;
                let prev = lot.volume * p.prev.unwrap_or(p.price) * p.unit;
                positions += now;
                prev_positions += prev;
                let cost = lot.purchase.unwrap_or(lot.volume * lot.open_price * p.unit);
                if cost.is_finite() {
                    open_profit += now - cost;
                }
                let m = moves.entry(lot.symbol.clone()).or_insert((0.0, 0.0));
                m.0 += now - prev;
                m.1 = p
                    .prev
                    .filter(|v| *v != 0.0)
                    .map_or(0.0, |v| (p.price / v - 1.0) * 100.0);
                closed &= p.closed;
                any_priced = true;
            }
            _ => {
                let v = lot.export_value();
                positions += v;
                prev_positions += v;
                if lot.owned() {
                    open_profit += lot.profit.unwrap_or(0.0);
                    if !unpriced.contains(&lot.symbol) {
                        unpriced.push(lot.symbol.clone());
                    }
                } else {
                    open_profit += v;
                }
            }
        }
    }
    let mut movers: Vec<Mover> = moves
        .into_iter()
        .map(|(symbol, (change, percent))| Mover {
            symbol,
            change,
            percent,
        })
        .collect();
    movers.sort_by(|a, b| b.change.abs().total_cmp(&a.change.abs()));
    Valuation {
        currency: currency.to_string(),
        equity: cash + positions,
        prev_equity: cash + prev_positions,
        cash,
        positions,
        open_profit,
        deposits: export.net_deposits(),
        count: export.open.len(),
        instruments: export.instruments(),
        unpriced,
        movers,
        closed: any_priced && closed,
        as_of: now_ms(),
    }
}

/// The account's value at each of `times`. `intraday`: today's positions and cash throughout
/// (before an instrument's first price of the day, its previous close).
pub fn history(
    export: &Export,
    tickers: &Tickers,
    priced: &HashMap<String, Priced>,
    times: &[f64],
    intraday: bool,
) -> Vec<Point> {
    let cash_now = export.cash_now();
    let lots: Vec<&Lot> = if intraday {
        export.open.iter().collect()
    } else {
        export.open.iter().chain(&export.closed).collect()
    };
    times
        .iter()
        .map(|&t| {
            let mut v = if intraday { cash_now } else { export.cash_at(t) };
            for lot in &lots {
                if !intraday && !lot.held(t) {
                    continue;
                }
                let p = tickers
                    .get(&lot.symbol)
                    .and_then(|t| t.as_ref())
                    .and_then(|t| priced.get(t));
                v += match p {
                    Some(p) if lot.owned() => {
                        let price = at_or_before(&p.points, t).unwrap_or_else(|| {
                            if intraday {
                                p.prev.or(p.points.first().map(|q| q.v)).unwrap_or(p.price)
                            } else if lot.open_price.is_finite() {
                                lot.open_price
                            } else {
                                p.points.first().map_or(p.price, |q| q.v)
                            }
                        });
                        lot.volume * price * p.rate_at(t)
                    }
                    _ if lot.close_at.is_none() => lot.export_value(),
                    // A closed CFD's result is in the cash once it closes; an owned instrument
                    // without prices counts at what it cost while it was held.
                    _ if !lot.owned() => 0.0,
                    _ => lot.purchase.unwrap_or(
                        lot.volume
                            * if lot.open_price.is_finite() {
                                lot.open_price
                            } else {
                                0.0
                            },
                    ),
                };
            }
            Point { at: t, v }
        })
        .collect()
}

/// The end of each trading day (Monday to Friday, local) from `start` to `end`, then `end`
/// itself; weekly (Fridays) when `weekly`.
pub fn day_grid(start: f64, end: f64, weekly: bool) -> Vec<f64> {
    let first = midnight(start);
    let mut out = Vec::new();
    let t0 = crate::services::clock::local::local_time(first);
    let mut days = civil_days(t0.wYear as i64, t0.wMonth as i64 - 1, t0.wDay as i64);
    loop {
        let next: Day = civil_from_days(days + 1);
        let close = local_ms(next, 0) - 1.0;
        let weekday = (days + 4).rem_euclid(7); // 0 = Sunday
        let wanted = if weekly {
            weekday == 5
        } else {
            (1..=5).contains(&weekday)
        };
        if close >= end {
            break;
        }
        if wanted && close >= start {
            out.push(close);
        }
        days += 1;
        if out.len() > 6000 {
            break;
        }
    }
    out.push(end);
    out
}

/// Every price time of the intraday series from `start` (merged within a minute, at most 320),
/// then `end`.
pub fn intraday_grid(priced: &HashMap<String, Priced>, start: f64, end: f64) -> Vec<f64> {
    let mut times: Vec<f64> = priced
        .values()
        .flat_map(|p| p.points.iter().map(|q| q.at))
        .filter(|t| *t >= start && *t < end)
        .collect();
    times.sort_by(f64::total_cmp);
    times.dedup_by(|b, a| *b - *a < 60_000.0);
    if times.len() > 320 {
        let step = times.len() as f64 / 320.0;
        times = (0..320).map(|i| times[(i as f64 * step) as usize]).collect();
    }
    if times.is_empty() {
        times.push(end - DAY_MS);
    }
    times.push(end);
    times
}

// ---------------------------------------------------------------- loading

/// The chart ranges, as the stock tiles name them, plus "max" (since the account opened).
pub const RANGES: [&str; 7] = ["1d", "5d", "1mo", "3mo", "6mo", "1y", "max"];

pub fn as_range(value: &str) -> &'static str {
    RANGES.iter().find(|r| **r == value).copied().unwrap_or("1d")
}

pub fn intraday(range: &str) -> bool {
    matches!(range, "1d" | "5d")
}

/// What Yahoo is asked for (range and interval) and where the chart starts, for `range`.
fn fetch_spec(range: &str, export: &Export, now: f64) -> (&'static str, &'static str, f64, bool) {
    let back = |days: f64| now - days * DAY_MS;
    match range {
        "1d" => ("1d", "5m", back(1.0), false),
        "5d" => ("5d", "30m", back(7.0), false),
        "1mo" => ("1mo", "1d", back(31.0), false),
        "3mo" => ("3mo", "1d", back(92.0), false),
        "6mo" => ("6mo", "1d", back(183.0), false),
        "1y" => ("1y", "1d", back(365.0), false),
        _ => {
            let start = export.first_at().map_or(back(365.0), |f| f.min(back(7.0)));
            let days = (now - start) / DAY_MS;
            let (r, i) = if days <= 360.0 {
                ("1y", "1d")
            } else if days <= 725.0 {
                ("2y", "1d")
            } else if days <= 1820.0 {
                ("5y", "1wk")
            } else {
                ("10y", "1wk")
            };
            (r, i, start, days > 730.0)
        }
    }
}

/// The account over a range: its value, the money put in, and (for "1d") the valuation now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Loaded {
    pub points: Vec<Point>,
    pub deposits: Vec<Point>,
    pub valuation: Valuation,
    /// Instruments Yahoo did not answer for.
    pub missing: Vec<String>,
    /// Why nothing could be priced (every request failed).
    pub error: Option<HttpError>,
}

struct Rates {
    unit: f64,
    points: Vec<Point>,
}

/// Prices the export over `range` (Yahoo, then the rates into `currency`) and computes its history.
pub fn load(
    export: Rc<Export>,
    tickers: Rc<Tickers>,
    currency: String,
    range: &str,
    done: impl FnOnce(Loaded) + 'static,
) {
    let now = now_ms();
    let range = as_range(range);
    let (yahoo_range, interval, start, weekly) = fetch_spec(range, &export, now);
    let intra = intraday(range);
    // The instruments held during the range (today's only, intraday).
    let mut wanted: Vec<String> = Vec::new();
    for lot in export
        .open
        .iter()
        .chain(if intra { [].iter() } else { export.closed.iter() })
    {
        if lot.close_at.is_some_and(|c| c < start) {
            continue;
        }
        if let Some(Some(t)) = tickers.get(&lot.symbol)
            && !wanted.contains(t)
        {
            wanted.push(t.clone());
        }
    }
    wanted.truncate(60);
    let tasks: Vec<Task<YahooChart>> = wanted
        .iter()
        .map(|t| {
            let t = t.clone();
            Box::new(move |cb: Cb<YahooChart>| yahoo_chart_at(&t, yahoo_range, interval, cb)) as Task<YahooChart>
        })
        .collect();
    let fx_days = (((now - start) / DAY_MS).ceil() as i64 + 7).clamp(14, 3650);
    all_settled(tasks, move |results| {
        let mut charts: Vec<(String, YahooChart)> = Vec::new();
        let mut missing = Vec::new();
        let mut error = None;
        for (t, r) in wanted.into_iter().zip(results) {
            match r {
                Ok(c) => charts.push((t, c)),
                Err(e) => {
                    missing.push(t);
                    error.get_or_insert(e);
                }
            }
        }
        // Yahoo's unit → (major currency, divisor).
        let unit_of = |c: &YahooChart| {
            let code = c.meta.currency.clone().unwrap_or_else(|| "USD".into());
            match minor_unit(&code) {
                Some(major) => (major.to_string(), 100.0),
                None => (code.to_uppercase(), 1.0),
            }
        };
        let mut codes: Vec<String> = charts.iter().map(|(_, c)| unit_of(c).0).collect();
        codes.sort();
        codes.dedup();
        codes.retain(|c| *c != currency);
        let rate_tasks: Vec<Task<Rates>> = codes
            .iter()
            .map(|code| {
                let (from, to) = (code.clone(), currency.clone());
                Box::new(move |cb: Cb<Rates>| {
                    fx_rate(&from.clone(), &to.clone(), move |rate| {
                        if intra {
                            return cb(rate.map(|unit| Rates {
                                unit,
                                points: Vec::new(),
                            }));
                        }
                        fx_points(&from, &to, fx_days, move |points| {
                            let points = points.unwrap_or_default();
                            match rate {
                                Ok(unit) => cb(Ok(Rates { unit, points })),
                                Err(e) => match points.last() {
                                    Some(last) => cb(Ok(Rates {
                                        unit: last.v,
                                        points: points.clone(),
                                    })),
                                    None => cb(Err(e)),
                                },
                            }
                        })
                    })
                }) as Task<Rates>
            })
            .collect();
        all_settled(rate_tasks, move |rates| {
            let rates: HashMap<String, Rates> = codes
                .into_iter()
                .zip(rates)
                .filter_map(|(c, r)| r.ok().map(|r| (c, r)))
                .collect();
            let mut priced: HashMap<String, Priced> = HashMap::new();
            for (t, c) in charts {
                let (major, divisor) = unit_of(&c);
                let (unit, rate_points) = if major == currency {
                    (1.0, Vec::new())
                } else if let Some(r) = rates.get(&major) {
                    (r.unit, r.points.clone())
                } else {
                    missing.push(t);
                    continue;
                };
                let price = c
                    .meta
                    .regular_market_price
                    .or_else(|| c.points.last().map(|p| p.v))
                    .unwrap_or(0.0);
                priced.insert(
                    t,
                    Priced {
                        currency: major,
                        price,
                        prev: if yahoo_range == "1d" {
                            c.meta.previous_close.or(c.meta.chart_previous_close)
                        } else {
                            None
                        },
                        unit: unit / divisor,
                        points: c.points.clone(),
                        rates: rate_points
                            .iter()
                            .map(|p| Point {
                                at: p.at,
                                v: p.v / divisor,
                            })
                            .collect(),
                        closed: market_closed(c.meta.regular, now),
                    },
                );
            }
            let valuation = valuation(&export, &tickers, &priced, &currency);
            let times = if intra {
                // Yahoo's "1d" is each market's latest session: a market that did not open today
                // (a holiday, a later time zone) still gives yesterday's. The day starts with the
                // latest session's day; the others hold their last price until then.
                let since = if range == "1d" {
                    let latest = priced
                        .values()
                        .filter_map(|p| p.points.first().map(|q| q.at))
                        .fold(f64::NEG_INFINITY, f64::max);
                    if latest.is_finite() {
                        midnight(latest)
                    } else {
                        now - DAY_MS
                    }
                } else {
                    f64::NEG_INFINITY
                };
                intraday_grid(&priced, since, now)
            } else {
                day_grid(start, now, weekly)
            };
            let mut points = history(&export, &tickers, &priced, &times, intra);
            // The last point is now: the valuation's own figure (live prices, today's rates).
            if let Some(last) = points.last_mut() {
                last.v = valuation.equity;
            }
            let deposits = if export.net_deposits().is_some() {
                times
                    .iter()
                    .map(|&t| Point {
                        at: t,
                        v: export.deposits_at(t),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let error = if priced.is_empty() && !missing.is_empty() {
                error
            } else {
                None
            };
            done(Loaded {
                points,
                deposits,
                valuation,
                missing,
                error,
            });
        });
    });
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::xlsx::parse;
    use crate::services::xlsx::tests::workbook;

    fn t(s: &str) -> Cell {
        Cell::Text(s.into())
    }
    fn n(v: f64) -> Cell {
        Cell::Num(v)
    }
    /// Excel's serial of a UTC date.
    fn serial(y: i64, m: i64, d: i64, h: f64) -> f64 {
        civil_days(y, m - 1, d) as f64 + 25_569.0 + h / 24.0
    }

    /// The newer layout: account rows on top, sheets in English, dates as serials.
    fn newer() -> Vec<Sheet> {
        let top = |title: &str| {
            vec![
                vec![t("Account number"), t("2675791")],
                vec![t(title)],
                vec![t("Date from (UTC)"), n(serial(2005, 12, 31, 0.0))],
                vec![t("Date to (UTC)"), n(serial(2026, 11, 27, 0.0))],
            ]
        };
        let mut closed = top("Closed Positions");
        closed.push(
            [
                "Instrument",
                "Ticker",
                "Category",
                "Type",
                "Volume",
                "Open Price",
                "Open Time (UTC)",
                "Close Price",
                "Close Time (UTC)",
                "Product",
                "Profit/Loss",
                "Gross Profit",
                "Purchase Value",
                "Sale Value",
            ]
            .map(t)
            .to_vec(),
        );
        closed.push(vec![
            t("Apple"),
            t("AAPL.US"),
            t("STOCK"),
            t("BUY"),
            n(2.0),
            n(150.0),
            n(serial(2026, 1, 5, 15.0)),
            n(180.0),
            n(serial(2026, 6, 1, 15.0)),
            t("My Trades"),
            n(200.0),
            n(200.0),
            n(1200.0),
            n(1400.0),
        ]);
        closed.push(vec![
            t("Profit/loss"),
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            n(200.0),
        ]);
        let mut cash = top("Cash Operations");
        cash.push(
            [
                "Type",
                "Instrument",
                "Ticker",
                "Category",
                "Time",
                "Amount",
                "ID",
                "Comment",
            ]
            .map(t)
            .to_vec(),
        );
        let op = |kind: &str, ticker: &str, at: f64, amount: f64, comment: &str| {
            vec![
                t(kind),
                Cell::Empty,
                t(ticker),
                Cell::Empty,
                n(at),
                n(amount),
                n(1234567890.0),
                t(comment),
            ]
        };
        cash.push(op("Deposit", "", serial(2026, 1, 2, 10.0), 10_000.0, "Deposit"));
        cash.push(op(
            "Stock purchase",
            "AAPL.US",
            serial(2026, 1, 5, 15.0),
            -1200.0,
            "OPEN BUY 2 @ 150.00",
        ));
        cash.push(op(
            "Stock purchase",
            "CDR.PL",
            serial(2026, 2, 3, 9.0),
            -2500.0,
            "OPEN BUY 10 @ 250.00",
        ));
        cash.push(op(
            "Stock sell",
            "AAPL.US",
            serial(2026, 6, 1, 15.0),
            1400.0,
            "CLOSE BUY 2 @ 180.00",
        ));
        cash.push(op(
            "Dividend",
            "CDR.PL",
            serial(2026, 7, 1, 9.0),
            30.0,
            "CDR.PL PLN 3.00/ SHR",
        ));
        cash.push(op("Withdrawal", "", serial(2026, 8, 1, 9.0), -1000.0, "Withdrawal"));
        cash.push(vec![
            t("Total"),
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            n(6730.0),
        ]);
        let mut open = vec![
            vec![t("Account number"), t("2675791")],
            vec![t("Open Positions")],
            vec![t("Report time (UTC)"), n(serial(2026, 11, 27, 13.0))],
            vec![t("Product"), t("Metric"), t("Amount"), t("Currency")],
            vec![t("My Trades"), t("Open position value"), n(2600.0), t("PLN")],
            vec![t("My Trades"), t("Open position profit"), n(100.0), t("PLN")],
            vec![],
            vec![t("Note")],
        ];
        open.push(
            [
                "Product",
                "Instrument/Position",
                "Ticker",
                "Category",
                "Type",
                "Volume",
                "Value",
                "Current price",
                "Open price",
                "Open time (UTC)",
                "Stop Loss",
                "Take Profit",
                "Net Profit %",
                "Net Profit",
                "Gross Profit",
            ]
            .map(t)
            .to_vec(),
        );
        // A summary row, then its position (whose ticker cell is empty).
        open.push(vec![
            t("My Trades"),
            t("CD Projekt"),
            t("CDR.PL"),
            t("STOCK"),
            Cell::Empty,
            n(10.0),
            n(2600.0),
        ]);
        open.push(vec![
            t("My Trades"),
            n(987654.0),
            Cell::Empty,
            Cell::Empty,
            t("BUY"),
            n(10.0),
            n(2600.0),
            n(260.0),
            n(250.0),
            n(serial(2026, 2, 3, 9.0)),
            Cell::Empty,
            Cell::Empty,
            n(4.0),
            n(100.0),
            n(100.0),
        ]);
        vec![
            Sheet {
                name: "Closed Positions".into(),
                rows: closed,
            },
            Sheet {
                name: "Cash Operations".into(),
                rows: cash,
            },
            Sheet {
                name: "Open Positions".into(),
                rows: open,
            },
        ]
    }

    #[test]
    fn reads_the_newer_layout() {
        let e = parse_export(
            &newer(),
            "C:\\Users\\x\\Downloads\\account_2675791_en_xlsx_2005-12-31_2026-11-27.xlsx",
        )
        .unwrap();
        assert_eq!(e.account, "2675791");
        assert_eq!(e.currency, "PLN");
        assert_eq!(e.file, "account_2675791_en_xlsx_2005-12-31_2026-11-27.xlsx");
        assert_eq!(e.open.len(), 1);
        let cdr = &e.open[0];
        assert_eq!(cdr.symbol, "CDR.PL");
        assert_eq!(cdr.name, "CD Projekt");
        assert_eq!(cdr.category, "STOCK");
        assert_eq!(cdr.volume, 10.0);
        assert_eq!(cdr.open_price, 250.0);
        assert_eq!(cdr.price, Some(260.0));
        assert_eq!(cdr.profit, Some(100.0));
        assert!(cdr.owned());
        assert_eq!(e.closed.len(), 1);
        assert_eq!(e.closed[0].symbol, "AAPL.US");
        assert_eq!(e.closed[0].close_price, Some(180.0));
        assert_eq!(e.closed[0].purchase, Some(1200.0));
        assert!(e.has_cash);
        assert_eq!(e.cash.len(), 6);
        assert_eq!(e.cash_now(), 6730.0);
        assert_eq!(e.net_deposits(), Some(9000.0));
        let feb = civil_days(2026, 1, 10) as f64 * DAY_MS;
        assert_eq!(e.cash_at(feb), 10_000.0 - 1200.0 - 2500.0);
        assert_eq!(e.flows_between(0.0, feb), 10_000.0);
        assert_eq!(e.instruments(), 1);
    }

    #[test]
    fn reads_the_older_layout_and_polish_headers() {
        // Old English layout: empty column A, labels above their values, "Symbol" columns.
        let open = Sheet {
            name: "OPEN POSITION 27112026".into(),
            rows: vec![
                vec![],
                vec![
                    Cell::Empty,
                    t("Name"),
                    t("Account"),
                    t("Currency"),
                    t("Balance"),
                    t("Equity"),
                ],
                vec![Cell::Empty, t("Jan K."), n(51234567.0), t("EUR"), n(1500.5), n(2500.0)],
                vec![],
                [
                    "",
                    "Position",
                    "Symbol",
                    "Type",
                    "Volume",
                    "Open time",
                    "Open price",
                    "Market price",
                    "Purchase value",
                    "SL",
                    "TP",
                    "Margin",
                    "Commission",
                    "Swap",
                    "Rollover",
                    "Gross P/L",
                    "Comment",
                ]
                .map(t)
                .to_vec(),
                vec![
                    Cell::Empty,
                    n(1.0),
                    t("VWCE.DE"),
                    t("BUY"),
                    n(8.0),
                    t("03.02.2026 09:15:00"),
                    n(120.0),
                    n(125.0),
                    n(960.0),
                    n(0.0),
                    n(0.0),
                    n(0.0),
                    n(0.0),
                    n(0.0),
                    n(0.0),
                    n(40.0),
                ],
                vec![
                    Cell::Empty,
                    n(2.0),
                    t("US500"),
                    t("SELL"),
                    n(0.1),
                    t("20.11.2026 10:00:00"),
                    n(6000.0),
                    n(5950.0),
                    n(600.0),
                    n(0.0),
                    n(0.0),
                    n(120.0),
                    n(0.0),
                    n(0.0),
                    n(0.0),
                    n(50.0),
                ],
                vec![Cell::Empty, t("Total"), Cell::Empty, Cell::Empty, n(8.1)],
            ],
        };
        let pending = Sheet {
            name: "PENDING ORDERS HISTORY".into(),
            rows: vec![
                ["Position", "Symbol", "Type", "Volume", "Open time", "Open price"]
                    .map(t)
                    .to_vec(),
                vec![n(3.0), t("AAPL.US"), t("BUY"), n(1.0), t("01.01.2026 10:00:00"), n(1.0)],
            ],
        };
        let cash = Sheet {
            name: "Operacje gotówkowe".into(),
            rows: vec![
                ["ID", "Typ", "Czas", "Symbol", "Komentarz", "Kwota"].map(t).to_vec(),
                vec![
                    n(1.0),
                    t("Wpłata"),
                    t("2026-01-02 10:00:00"),
                    Cell::Empty,
                    t("x"),
                    t("2 000,00"),
                ],
                vec![
                    n(2.0),
                    t("Zakup akcji/ETF"),
                    t("2026-02-03 09:15:00"),
                    t("VWCE.DE"),
                    t("OPEN BUY 8 @ 120.00"),
                    n(-960.0),
                ],
            ],
        };
        let e = parse_export(&[open, pending, cash], "export.xlsx").unwrap();
        assert_eq!(e.account, "51234567");
        assert_eq!(e.currency, "EUR");
        assert_eq!(e.balance, Some(1500.5));
        assert_eq!(e.cash_now(), 1500.5);
        assert_eq!(e.open.len(), 2, "pending orders are not positions");
        let vwce = &e.open[0];
        assert_eq!(vwce.symbol, "VWCE.DE");
        assert_eq!(vwce.purchase, Some(960.0));
        assert_eq!(vwce.profit, Some(40.0));
        assert_eq!(vwce.open_at, parse_time("2026-02-03 09:15").unwrap());
        assert!(vwce.owned());
        assert_eq!(vwce.export_value(), 1000.0);
        let cfd = &e.open[1];
        assert!(cfd.sell && !cfd.owned());
        assert_eq!(cfd.export_value(), 50.0);
        assert_eq!(e.cash.len(), 2);
        assert!(e.cash[0].flow && !e.cash[1].flow);
        assert_eq!(e.cash[0].amount, 2000.0);
        assert!(parse_export(&[Sheet::default()], "x.xlsx").is_err());
    }

    #[test]
    fn through_a_real_xlsx_file() {
        let sheets = newer();
        let book = workbook(
            &sheets
                .iter()
                .map(|s| (s.name.as_str(), s.rows.clone()))
                .collect::<Vec<_>>(),
        );
        let read = parse(&book).unwrap();
        assert_eq!(read, sheets);
        let e = parse_export(&read, "PLN_1234567_2026-01-01_2026-11-27.xlsx").unwrap();
        assert_eq!(e.account, "2675791");
        assert_eq!(e.open.len(), 1);
    }

    #[test]
    fn names_numbers_and_times() {
        assert_eq!(norm("Czas otwarcia (UTC)"), "czasotwarciautc");
        assert_eq!(column_named("Open Time (UTC)"), Some(Col::OpenTime));
        assert_eq!(column_named("Cena zamknięcia"), Some(Col::ClosePrice));
        assert_eq!(column_named("Net Profit %"), None);
        assert_eq!(column_named("Gross P/L"), Some(Col::GrossProfit));
        assert_eq!(column_named("Instrument/Position"), Some(Col::Instrument));
        assert_eq!(column_named("Open Conversion Rate"), None);
        assert_eq!(parse_number("1 234,56"), Some(1234.56));
        assert_eq!(parse_number("1,234.56"), Some(1234.56));
        assert_eq!(parse_number("-12.5"), Some(-12.5));
        assert_eq!(parse_number("abc"), None);
        let day = civil_days(2026, 10, 27) as f64 * DAY_MS;
        assert_eq!(
            parse_time("27.11.2026 14:05:30"),
            Some(day + (14.0 * 3600.0 + 5.0 * 60.0 + 30.0) * 1000.0)
        );
        assert_eq!(parse_time("2026-11-27T14:05:30Z"), parse_time("27/11/2026 14:05:30"));
        assert_eq!(parse_time("27.11.2026"), Some(day));
        assert_eq!(parse_time("nonsense"), None);
        assert_eq!(time_of(&n(serial(2026, 11, 27, 12.0))), Some(day + 12.0 * 3_600_000.0));
        assert_eq!(
            from_file_name("account_ike_52537140_en_xlsx_2005-12-31_2025-12-22.xlsx")
                .0
                .as_deref(),
            Some("IKE 52537140")
        );
        assert_eq!(
            from_file_name("PLN_1234567_2025-01-01_2025-12-31.xlsx"),
            (Some("1234567".into()), Some("PLN".into()))
        );
        assert!(export_name("account_2675791_pl_xlsx_2005-12-31_2026-11-27.xlsx"));
        assert!(export_name("EUR_7654321_2025-01-01_2025-12-31.xlsx"));
        assert!(!export_name("budget.xlsx"));
        assert!(same_account(
            "C:\\d\\account_2675791_pl_xlsx_2005-12-31_2026-11-20.xlsx",
            "account_2675791_pl_xlsx_2005-12-31_2026-11-27.xlsx"
        ));
        assert!(!same_account(
            "C:\\d\\account_2675791_pl_xlsx_2005-12-31_2026-11-20.xlsx",
            "account_ike_52537140_pl_xlsx_2005-12-31_2026-11-27.xlsx"
        ));
    }

    #[test]
    fn symbols_for_yahoo() {
        let none = HashMap::new();
        assert_eq!(yahoo_ticker("CDR.PL", &none).as_deref(), Some("CDR.WA"));
        assert_eq!(yahoo_ticker("aapl.us", &none).as_deref(), Some("AAPL"));
        assert_eq!(yahoo_ticker("VUAA.UK", &none).as_deref(), Some("VUAA.L"));
        assert_eq!(yahoo_ticker("VWCE.DE", &none).as_deref(), Some("VWCE.DE"));
        assert_eq!(yahoo_ticker("AAPL.US_4", &none), None);
        assert_eq!(yahoo_ticker("US500", &none), None);
        let o = parse_overrides("brkb.us = BRK-B; XYZ.PL=ABC.WA");
        assert_eq!(yahoo_ticker("BRKB.US", &o).as_deref(), Some("BRK-B"));
        assert_eq!(yahoo_ticker("XYZ.PL", &o).as_deref(), Some("ABC.WA"));
    }

    #[test]
    fn values_the_account() {
        let e = parse_export(&newer(), "account_2675791_en_xlsx_2005-12-31_2026-11-27.xlsx").unwrap();
        let tickers = tickers_of(&e, &HashMap::new());
        assert_eq!(tickers.get("CDR.PL"), Some(&Some("CDR.WA".to_string())));
        let mut priced = HashMap::new();
        priced.insert(
            "CDR.WA".to_string(),
            Priced {
                currency: "PLN".into(),
                price: 270.0,
                prev: Some(265.0),
                unit: 1.0,
                ..Default::default()
            },
        );
        let v = valuation(&e, &tickers, &priced, "PLN");
        assert_eq!(v.cash, 6730.0);
        assert_eq!(v.positions, 2700.0);
        assert_eq!(v.equity, 9430.0);
        assert_eq!(v.prev_equity, 9380.0);
        assert_eq!(v.day_change(), 50.0);
        assert_eq!(v.open_profit, 200.0);
        assert_eq!(v.total_profit(), Some(430.0));
        assert!(v.unpriced.is_empty());
        assert_eq!(v.movers[0].symbol, "CDR.PL");
        assert_eq!(v.movers[0].change, 50.0);
        // Without a price, the export's own value.
        let v = valuation(&e, &tickers, &HashMap::new(), "PLN");
        assert_eq!(v.equity, 6730.0 + 2600.0);
        assert_eq!(v.unpriced, vec!["CDR.PL".to_string()]);
    }

    #[test]
    fn history_follows_cash_and_holdings() {
        let e = parse_export(&newer(), "account_2675791_en_xlsx_2005-12-31_2026-11-27.xlsx").unwrap();
        let tickers = tickers_of(&e, &HashMap::new());
        let day = |m: i64, d: i64| civil_days(2026, m - 1, d) as f64 * DAY_MS + 20.0 * 3_600_000.0;
        let mut priced = HashMap::new();
        priced.insert(
            "AAPL".to_string(),
            Priced {
                currency: "USD".into(),
                price: 200.0,
                unit: 4.0,
                points: vec![
                    Point {
                        at: day(1, 5),
                        v: 150.0,
                    },
                    Point {
                        at: day(3, 2),
                        v: 160.0,
                    },
                ],
                rates: vec![Point { at: day(1, 1), v: 4.0 }, Point { at: day(3, 1), v: 3.9 }],
                ..Default::default()
            },
        );
        priced.insert(
            "CDR.WA".to_string(),
            Priced {
                currency: "PLN".into(),
                price: 270.0,
                unit: 1.0,
                points: vec![
                    Point {
                        at: day(2, 3),
                        v: 250.0,
                    },
                    Point {
                        at: day(9, 1),
                        v: 280.0,
                    },
                ],
                ..Default::default()
            },
        );
        let times = [day(1, 3), day(1, 6), day(3, 3), day(7, 2), day(9, 2)];
        let h = history(&e, &tickers, &priced, &times, false);
        // Only the deposit.
        assert_eq!(h[0].v, 10_000.0);
        // AAPL bought for 1200: 2 × 150 × 4.
        assert_eq!(h[1].v, 10_000.0 - 1200.0 + 1200.0);
        // AAPL at 160 × 3.9, CDR at 250.
        assert!((h[2].v - (10_000.0 - 1200.0 - 2500.0 + 2.0 * 160.0 * 3.9 + 2500.0)).abs() < 1e-6);
        // AAPL sold, a dividend in.
        assert_eq!(h[3].v, 10_000.0 - 1200.0 - 2500.0 + 1400.0 + 30.0 + 2500.0);
        // A withdrawal, CDR at 280.
        assert_eq!(h[4].v, 6730.0 + 2800.0);
        let intra = history(&e, &tickers, &priced, &[day(9, 2)], true);
        assert_eq!(intra[0].v, 6730.0 + 2800.0);
    }

    #[test]
    fn grids() {
        let mon = civil_days(2026, 10, 23) as f64 * DAY_MS + 12.0 * 3_600_000.0;
        let end = mon + 7.0 * DAY_MS;
        let g = day_grid(mon, end, false);
        // Mon–Fri, then the next Monday's end is past `end`: 5 closes and `end`.
        assert_eq!(g.len(), 6, "{g:?}");
        assert_eq!(*g.last().unwrap(), end);
        let w = day_grid(mon, mon + 21.0 * DAY_MS, true);
        assert_eq!(w.len(), 4);
        let mut priced = HashMap::new();
        priced.insert(
            "A".to_string(),
            Priced {
                points: (0..500)
                    .map(|i| Point {
                        at: i as f64 * 300_000.0,
                        v: 1.0,
                    })
                    .collect(),
                ..Default::default()
            },
        );
        let g = intraday_grid(&priced, f64::NEG_INFINITY, 1e12);
        assert_eq!(g.len(), 321);
        // From `start` on only.
        let g = intraday_grid(&priced, 400.0 * 300_000.0, 1e12);
        assert_eq!(g.len(), 101);
    }
}
