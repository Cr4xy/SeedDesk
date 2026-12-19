//! Non-secret profile inventory and typed editing. Raw settings are retained,
//! never rebuilt from the device summaries. No function here opens a bus.
use super::{dbus_util, enterprise::replace, nm};
use seeddesk_app_services::dbus::Value;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProfileIdentity {
    pub owner: String,
    pub path: String,
    pub uuid: String,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ActiveIdentity {
    pub owner: String,
    pub path: String,
    pub uuid: String,
    pub profile_path: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileEntry {
    pub owner: String,
    pub path: String,
    pub uuid: Option<String>,
    pub name: Option<String>,
    pub kind: Option<String>,
    pub vpn_service_type: Option<String>,
    pub version: Option<u64>,
    pub unreadable: Option<Failure>,
}
impl ProfileEntry {
    pub fn identity(&self) -> Option<ProfileIdentity> {
        Some(ProfileIdentity {
            owner: self.owner.clone(),
            path: self.path.clone(),
            uuid: self.uuid.clone()?,
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveConnection {
    pub identity: ActiveIdentity,
    pub name: String,
    pub kind: String,
    pub state: u32,
    pub devices: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inventory {
    pub owner: String,
    pub editing_supported: bool,
    pub profiles: Vec<ProfileEntry>,
    pub active: Vec<ActiveConnection>,
}
#[derive(Clone, PartialEq)]
pub struct Snapshot {
    pub identity: ProfileIdentity,
    pub version: u64,
    pub settings: Value,
}
// Even non-secret settings contain private network identities/certificate paths.
impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snapshot")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Unavailable,
    Permission,
    Changed,
    UnsupportedVersion,
    InvalidProfile,
    Refused,
    Uncertain,
    Validation(String),
}
impl Failure {
    pub fn message(&self) -> &str {
        match self {
        Self::Unavailable=>"NetworkManager is unavailable. Retry when the network service is running.",
        Self::Permission=>"This session is not allowed to change that profile. Complete the system authorization prompt and retry.",
        Self::Changed=>"This profile changed elsewhere or NetworkManager restarted. Reload it before retrying.",
        Self::UnsupportedVersion=>"Editing profiles requires NetworkManager 1.44 or newer with profile version checks.",
        Self::InvalidProfile=>"The network manager did not return a usable profile identity or settings.",
        Self::Refused=>"NetworkManager refused the operation. Check the profile settings and system authorization.",
        Self::Uncertain=>"NetworkManager stopped answering. The change may have happened; refresh the profiles before retrying.",
        Self::Validation(message)=>message,
    }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Inventory(Result<Inventory, Failure>),
    Loaded {
        token: u64,
        result: Result<Snapshot, Failure>,
    },
    Created {
        token: u64,
        result: Result<ProfileIdentity, Failure>,
    },
    Saved {
        token: u64,
        result: Result<super::profile_client::SaveReceipt, Failure>,
    },
    Deleted {
        token: u64,
        result: Result<ProfileIdentity, Failure>,
    },
    ActivationRequested {
        token: u64,
        result: Result<ActiveIdentity, Failure>,
    },
    DeactivationRequested {
        token: u64,
        result: Result<ActiveIdentity, Failure>,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    V4,
    V6,
}
impl Family {
    pub const fn section(self) -> &'static str {
        match self {
            Self::V4 => "ipv4",
            Self::V6 => "ipv6",
        }
    }
    fn accepts(self, ip: IpAddr) -> bool {
        matches!(
            (self, ip),
            (Self::V4, IpAddr::V4(_)) | (Self::V6, IpAddr::V6(_))
        )
    }
    fn max_prefix(self) -> u32 {
        if self == Self::V4 {
            32
        } else {
            128
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Method {
    Auto,
    Manual,
    Disabled,
    Unsupported(String),
}
impl Method {
    pub fn wire(&self) -> &str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
            Self::Disabled => "disabled",
            Self::Unsupported(s) => s,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOnly {
    UnsupportedMethod,
    UnsupportedValue,
    LegacyRepresentation,
    DisabledMethod,
}
#[derive(Clone, Debug, PartialEq)]
pub struct AddressRow {
    pub cidr: String,
    raw: Value,
}
impl AddressRow {
    pub fn new(cidr: String) -> Self {
        Self {
            cidr,
            raw: Value::empty_options(),
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct RouteRow {
    pub destination: String,
    pub next_hop: String,
    pub metric: String,
    raw: Value,
}
impl RouteRow {
    pub fn new() -> Self {
        Self {
            destination: String::new(),
            next_hop: String::new(),
            metric: String::new(),
            raw: Value::empty_options(),
        }
    }
}
impl Default for RouteRow {
    fn default() -> Self {
        Self::new()
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct IpDraft {
    pub family: Family,
    pub method: Method,
    pub addresses: Vec<AddressRow>,
    pub gateway: String,
    pub dns: String,
    pub search_domains: String,
    pub ignore_auto_dns: bool,
    pub routes: Vec<RouteRow>,
    pub never_default: bool,
    pub route_metric: String,
    readonly: Vec<(IpField, ReadOnly)>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpField {
    Method,
    Addresses,
    Gateway,
    Dns,
    SearchDomains,
    IgnoreAutoDns,
    Routes,
    NeverDefault,
    RouteMetric,
}
const DISABLED_FIELDS: [IpField; 5] = [
    IpField::Addresses,
    IpField::Gateway,
    IpField::Dns,
    IpField::SearchDomains,
    IpField::Routes,
];

fn read_rows<T>(
    s: &Value,
    modern: &str,
    legacy: &str,
    field: IpField,
    readonly: &mut Vec<(IpField, ReadOnly)>,
    mut parse: impl FnMut(&Value, &mut bool) -> T,
) -> Vec<T> {
    let mut rows = Vec::new();
    if let Some(v) = s.entry(modern) {
        if !is_dict_array(v) {
            readonly.push((field, ReadOnly::UnsupportedValue));
        } else {
            for row in v.as_items().unwrap_or_default() {
                let mut invalid = false;
                rows.push(parse(row, &mut invalid));
                if invalid {
                    readonly.push((field, ReadOnly::UnsupportedValue));
                }
            }
        }
    } else if s
        .entry(legacy)
        .and_then(Value::as_items)
        .is_some_and(|v| !v.is_empty())
    {
        readonly.push((field, ReadOnly::LegacyRepresentation));
    }
    rows
}

fn remove_row<T>(rows: &mut Vec<T>, index: usize, missing: &str) -> Result<(), String> {
    if index >= rows.len() {
        return Err(missing.into());
    }
    rows.remove(index);
    Ok(())
}

impl IpDraft {
    pub fn read_only(&self, field: IpField) -> Option<ReadOnly> {
        if self.method == Method::Disabled && DISABLED_FIELDS.contains(&field) {
            return Some(ReadOnly::DisabledMethod);
        }
        self.readonly
            .iter()
            .find(|(f, _)| *f == field)
            .map(|(_, r)| *r)
    }
    pub fn from_settings(settings: &Value, family: Family) -> Self {
        let empty = Value::empty_options();
        let s = settings.entry(family.section()).unwrap_or(&empty);
        let method = match s.entry("method").and_then(Value::as_str).unwrap_or("auto") {
            "auto" => Method::Auto,
            "manual" => Method::Manual,
            "disabled" => Method::Disabled,
            other => Method::Unsupported(other.into()),
        };
        let mut d = Self {
            family,
            method,
            addresses: vec![],
            gateway: nm::text(s, "gateway"),
            dns: String::new(),
            search_domains: nm::strings(s, "dns-search").join("\n"),
            ignore_auto_dns: nm::flag(s, "ignore-auto-dns").unwrap_or(false),
            routes: vec![],
            never_default: nm::flag(s, "never-default").unwrap_or(false),
            route_metric: String::new(),
            readonly: vec![],
        };
        if matches!(d.method, Method::Unsupported(_)) {
            for f in [IpField::Method, IpField::Addresses, IpField::Gateway] {
                d.readonly.push((f, ReadOnly::UnsupportedMethod));
            }
        }
        d.addresses = read_rows(
            s,
            "address-data",
            "addresses",
            IpField::Addresses,
            &mut d.readonly,
            |row, invalid| {
                let cidr = format!("{}/{}", nm::text(row, "address"), nm::number(row, "prefix"));
                if !matches!(unvariant_opt(row.entry("prefix")), Some(Value::U32(_)))
                    || parse_cidr(&cidr, family).is_err()
                {
                    *invalid = true;
                }
                AddressRow {
                    cidr,
                    raw: row.clone(),
                }
            },
        );
        d.routes = read_rows(
            s,
            "route-data",
            "routes",
            IpField::Routes,
            &mut d.readonly,
            |row, invalid| {
                let destination =
                    format!("{}/{}", nm::text(row, "dest"), nm::number(row, "prefix"));
                let next_hop = nm::text(row, "next-hop");
                let metric = match unvariant_opt(row.entry("metric")) {
                    None => String::new(),
                    Some(Value::U32(n)) => n.to_string(),
                    _ => {
                        *invalid = true;
                        String::new()
                    }
                };
                if !matches!(unvariant_opt(row.entry("prefix")), Some(Value::U32(_)))
                    || parse_cidr(&destination, family).is_err()
                    || (!next_hop.is_empty() && parse_ip(&next_hop, family).is_err())
                {
                    *invalid = true;
                }
                RouteRow {
                    destination,
                    next_hop,
                    metric,
                    raw: row.clone(),
                }
            },
        );
        let dns = if let Some(v) = s.entry("dns-data") {
            read_strings(v).and_then(|xs| {
                xs.into_iter()
                    .map(|s| parse_ip(&s, family).map(|_| s))
                    .collect::<Result<Vec<_>, _>>()
                    .ok()
            })
        } else {
            s.entry("dns")
                .map(|v| read_dns(v, family))
                .unwrap_or(Some(vec![]))
        };
        match dns {
            Some(xs) => d.dns = xs.join("\n"),
            None => d.readonly.push((IpField::Dns, ReadOnly::UnsupportedValue)),
        }
        match unvariant_opt(s.entry("route-metric")) {
            None | Some(Value::I64(-1)) => {}
            Some(Value::I64(n)) if *n >= 0 && *n <= i64::from(u32::MAX) => {
                d.route_metric = n.to_string()
            }
            _ => d
                .readonly
                .push((IpField::RouteMetric, ReadOnly::UnsupportedValue)),
        }
        for (key, field, signature) in [
            ("gateway", IpField::Gateway, "s"),
            ("dns-search", IpField::SearchDomains, "as"),
            ("ignore-auto-dns", IpField::IgnoreAutoDns, "b"),
            ("never-default", IpField::NeverDefault, "b"),
        ] {
            if s.entry(key)
                .is_some_and(|v| unvariant(v).signature() != signature)
            {
                d.readonly.push((field, ReadOnly::UnsupportedValue));
            }
        }
        d
    }
    fn check(&self, field: IpField) -> Result<(), String> {
        if self.read_only(field).is_some() {
            Err("This field uses settings this editor cannot safely change.".into())
        } else {
            Ok(())
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub name: String,
    pub autoconnect: bool,
    pub ipv4: IpDraft,
    pub ipv6: IpDraft,
}
impl Draft {
    pub fn from_snapshot(s: &Snapshot) -> Self {
        let c = s.settings.entry("connection");
        Self {
            name: c.map(|c| nm::text(c, "id")).unwrap_or_default(),
            autoconnect: c
                .and_then(|c| c.entry("autoconnect"))
                .and_then(Value::as_bool)
                .unwrap_or(true),
            ipv4: IpDraft::from_settings(&s.settings, Family::V4),
            ipv6: IpDraft::from_settings(&s.settings, Family::V6),
        }
    }
    pub fn ip(&self, f: Family) -> &IpDraft {
        if f == Family::V4 {
            &self.ipv4
        } else {
            &self.ipv6
        }
    }
    fn ip_mut(&mut self, f: Family) -> &mut IpDraft {
        if f == Family::V4 {
            &mut self.ipv4
        } else {
            &mut self.ipv6
        }
    }
    pub fn edit(&mut self, action: Edit) -> Result<(), String> {
        match action {
            Edit::Name(s) => self.name = s,
            Edit::Autoconnect(b) => self.autoconnect = b,
            Edit::Method(f, m) => {
                let d = self.ip_mut(f);
                d.check(IpField::Method)?;
                if matches!(m, Method::Unsupported(_)) {
                    return Err("Choose automatic, manual or disabled addressing.".into());
                }
                if m == Method::Disabled {
                    for field in DISABLED_FIELDS {
                        d.check(field)?;
                    }
                    d.addresses.clear();
                    d.gateway.clear();
                    d.dns.clear();
                    d.search_domains.clear();
                    d.routes.clear();
                }
                d.method = m;
            }
            Edit::Text(f, field, text) => {
                let d = self.ip_mut(f);
                d.check(field)?;
                match field {
                    IpField::Gateway => d.gateway = text,
                    IpField::Dns => d.dns = text,
                    IpField::SearchDomains => d.search_domains = text,
                    IpField::RouteMetric => d.route_metric = text,
                    _ => return Err("This field requires a choice or a list action.".into()),
                }
            }
            Edit::Toggle(f, field, b) => {
                let d = self.ip_mut(f);
                d.check(field)?;
                match field {
                    IpField::IgnoreAutoDns => d.ignore_auto_dns = b,
                    IpField::NeverDefault => d.never_default = b,
                    _ => return Err("This field is not a switch.".into()),
                }
            }
            Edit::AddAddress(f) => {
                let d = self.ip_mut(f);
                d.check(IpField::Addresses)?;
                d.addresses.push(AddressRow::new(String::new()));
            }
            Edit::Address(f, n, text) => {
                let d = self.ip_mut(f);
                d.check(IpField::Addresses)?;
                d.addresses
                    .get_mut(n)
                    .ok_or("That address is no longer in the draft.")?
                    .cidr = text;
            }
            Edit::RemoveAddress(f, n) => {
                let d = self.ip_mut(f);
                d.check(IpField::Addresses)?;
                remove_row(
                    &mut d.addresses,
                    n,
                    "That address is no longer in the draft.",
                )?;
            }
            Edit::AddRoute(f) => {
                let d = self.ip_mut(f);
                d.check(IpField::Routes)?;
                d.routes.push(RouteRow::new());
            }
            Edit::Route(f, n, field, text) => {
                let d = self.ip_mut(f);
                d.check(IpField::Routes)?;
                let r = d
                    .routes
                    .get_mut(n)
                    .ok_or("That route is no longer in the draft.")?;
                match field {
                    RouteField::Destination => r.destination = text,
                    RouteField::NextHop => r.next_hop = text,
                    RouteField::Metric => r.metric = text,
                }
            }
            Edit::RemoveRoute(f, n) => {
                let d = self.ip_mut(f);
                d.check(IpField::Routes)?;
                remove_row(&mut d.routes, n, "That route is no longer in the draft.")?;
            }
        }
        Ok(())
    }
    /// Validation and patching are one operation: unchanged unsupported values never get parsed or rewritten.
    pub fn patched(&self, s: &Snapshot) -> Result<Value, String> {
        let original = Self::from_snapshot(s);
        let mut out = s.settings.clone();
        if self.name != original.name || self.autoconnect != original.autoconnect {
            validate_name(&self.name)?;
            if out.entry("connection").is_none() {
                return Err("The profile has no connection settings.".into());
            }
            dbus_util::update_section(&mut out, "connection", |c| {
                if self.name != original.name {
                    replace(c, "id", Value::Str(self.name.clone()), true);
                }
                if self.autoconnect != original.autoconnect {
                    replace(c, "autoconnect", Value::Bool(self.autoconnect), true);
                }
            });
        }
        patch_ip(&mut out, &original.ipv4, &self.ipv4)?;
        patch_ip(&mut out, &original.ipv6, &self.ipv6)?;
        Ok(out)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteField {
    Destination,
    NextHop,
    Metric,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Name(String),
    Autoconnect(bool),
    Method(Family, Method),
    Text(Family, IpField, String),
    Toggle(Family, IpField, bool),
    AddAddress(Family),
    Address(Family, usize, String),
    RemoveAddress(Family, usize),
    AddRoute(Family),
    Route(Family, usize, RouteField, String),
    RemoveRoute(Family, usize),
}

fn check_patch_control(old: &IpDraft, draft: &IpDraft, field: IpField) -> Result<(), String> {
    if old.read_only(field) == Some(ReadOnly::DisabledMethod) && draft.method != Method::Disabled {
        Ok(())
    } else {
        old.check(field)
    }
}
fn patch_ip(out: &mut Value, old: &IpDraft, d: &IpDraft) -> Result<(), String> {
    if d == old {
        return Ok(());
    }
    let check = |changed: bool, field: IpField| -> Result<bool, String> {
        if changed {
            check_patch_control(old, d, field)?;
        }
        Ok(changed)
    };
    let mut s = out
        .entry(d.family.section())
        .cloned()
        .unwrap_or_else(Value::empty_options);
    if check(d.method != old.method, IpField::Method)? {
        if matches!(d.method, Method::Unsupported(_)) {
            return Err("Choose automatic, manual or disabled addressing.".into());
        }
        replace(&mut s, "method", Value::Str(d.method.wire().into()), true);
    }
    if check(d.addresses != old.addresses, IpField::Addresses)? {
        let rows = d
            .addresses
            .iter()
            .map(|a| {
                let (ip, p) = parse_cidr(&a.cidr, d.family)?;
                let mut row = a.raw.clone();
                dbus_util::set_props(
                    &mut row,
                    [
                        ("address", Value::Str(ip.to_string())),
                        ("prefix", Value::U32(p)),
                    ],
                );
                Ok(row)
            })
            .collect::<Result<Vec<_>, String>>()?;
        remove(&mut s, "addresses");
        replace(&mut s, "address-data", dict_array(rows), true);
    }
    if d.method == Method::Manual
        && (d.method != old.method || d.addresses != old.addresses)
        && d.addresses.is_empty()
    {
        return Err("Manual addressing needs at least one CIDR address.".into());
    }
    if d.method == Method::Disabled
        && d.method != old.method
        && (!d.addresses.is_empty() || !d.gateway.is_empty())
    {
        return Err("Remove addresses and the gateway before disabling addressing.".into());
    }
    if check(d.gateway != old.gateway, IpField::Gateway)? {
        if !d.gateway.is_empty() {
            parse_ip(&d.gateway, d.family)?;
        }
        if d.never_default && !d.gateway.is_empty() {
            return Err(
                "Remove the gateway when this profile must not provide a default route.".into(),
            );
        }
        set_optional(
            &mut s,
            "gateway",
            (!d.gateway.is_empty()).then(|| Value::Str(d.gateway.clone())),
        );
    }
    if check(d.dns != old.dns, IpField::Dns)? {
        let ips = list(&d.dns)
            .into_iter()
            .map(|s| parse_ip(&s, d.family))
            .collect::<Result<Vec<_>, _>>()?;
        remove(&mut s, "dns-data");
        replace(&mut s, "dns", dns_wire(&ips, d.family), true);
    }
    if check(
        d.search_domains != old.search_domains,
        IpField::SearchDomains,
    )? {
        let domains = list(&d.search_domains);
        for domain in &domains {
            validate_domain(domain)?;
        }
        replace(&mut s, "dns-search", string_array(&domains), true);
    }
    if check(
        d.ignore_auto_dns != old.ignore_auto_dns,
        IpField::IgnoreAutoDns,
    )? {
        replace(
            &mut s,
            "ignore-auto-dns",
            Value::Bool(d.ignore_auto_dns),
            true,
        );
    }
    if check(d.routes != old.routes, IpField::Routes)? {
        let rows = d
            .routes
            .iter()
            .map(|r| {
                let (ip, p) = parse_cidr(&r.destination, d.family)?;
                let mut row = r.raw.clone();
                dbus_util::set_props(
                    &mut row,
                    [
                        ("dest", Value::Str(ip.to_string())),
                        ("prefix", Value::U32(p)),
                    ],
                );
                let hop = if r.next_hop.is_empty() {
                    None
                } else {
                    Some(Value::Str(parse_ip(&r.next_hop, d.family)?.to_string()))
                };
                set_optional(&mut row, "next-hop", hop);
                set_optional(&mut row, "metric", parse_metric(&r.metric)?.map(Value::U32));
                Ok(row)
            })
            .collect::<Result<Vec<_>, String>>()?;
        remove(&mut s, "routes");
        replace(&mut s, "route-data", dict_array(rows), true);
    }
    if check(d.never_default != old.never_default, IpField::NeverDefault)? {
        if d.never_default && !d.gateway.is_empty() {
            return Err(
                "Remove the gateway when this profile must not provide a default route.".into(),
            );
        }
        replace(&mut s, "never-default", Value::Bool(d.never_default), true);
    }
    if check(d.route_metric != old.route_metric, IpField::RouteMetric)? {
        replace(
            &mut s,
            "route-metric",
            Value::I64(parse_metric(&d.route_metric)?.map(i64::from).unwrap_or(-1)),
            true,
        );
    }
    replace(out, d.family.section(), s, false);
    Ok(())
}
pub fn remove(map: &mut Value, name: &str) {
    if let Value::Array { items, .. } = map {
        items.retain(|e| !matches!(e,Value::DictEntry(k,_) if k.as_str()==Some(name)));
    }
}
fn set_optional(map: &mut Value, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        replace(map, key, value, true)
    } else {
        remove(map, key)
    }
}
pub fn dict_array(items: Vec<Value>) -> Value {
    dbus_util::dict_array(items)
}
pub fn string_array(items: &[String]) -> Value {
    dbus_util::str_array(items.iter().cloned())
}
pub fn settings(sections: impl IntoIterator<Item = (String, Value)>) -> Value {
    Value::Array {
        element: "{sa{sv}}".into(),
        items: sections
            .into_iter()
            .map(|(k, v)| Value::DictEntry(Box::new(Value::Str(k)), Box::new(v)))
            .collect(),
    }
}
pub fn unvariant(v: &Value) -> &Value {
    if let Value::Variant(v) = v {
        unvariant(v)
    } else {
        v
    }
}
fn unvariant_opt(v: Option<&Value>) -> Option<&Value> {
    v.map(unvariant)
}
fn is_dict_array(v: &Value) -> bool {
    matches!(unvariant(v), Value::Array { element, items } if element == "a{sv}" && items.iter().all(valid_sv))
}
fn read_strings(v: &Value) -> Option<Vec<String>> {
    match unvariant(v) {
        Value::Array { element, items } if element == "s" => items
            .iter()
            .map(|v| {
                if let Value::Str(s) = v {
                    Some(s.clone())
                } else {
                    None
                }
            })
            .collect(),
        _ => None,
    }
}
fn read_dns(v: &Value, f: Family) -> Option<Vec<String>> {
    let Value::Array { element, items } = unvariant(v) else {
        return None;
    };
    if element != if f == Family::V4 { "u" } else { "ay" } {
        return None;
    }
    items
        .iter()
        .map(|v| match (f, v) {
            (Family::V4, Value::U32(n)) => Some(Ipv4Addr::from(n.to_ne_bytes()).to_string()),
            (Family::V6, v) => {
                let bytes: [u8; 16] = v.as_bytes()?.try_into().ok()?;
                Some(Ipv6Addr::from(bytes).to_string())
            }
            _ => None,
        })
        .collect()
}
fn dns_wire(ips: &[IpAddr], f: Family) -> Value {
    Value::Array {
        element: if f == Family::V4 { "u" } else { "ay" }.into(),
        items: ips
            .iter()
            .map(|ip| match ip {
                IpAddr::V4(ip) => Value::U32(u32::from_ne_bytes(ip.octets())),
                IpAddr::V6(ip) => Value::bytes(&ip.octets()),
            })
            .collect(),
    }
}
pub fn list(s: &str) -> Vec<String> {
    s.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}
pub fn parse_ip(s: &str, f: Family) -> Result<IpAddr, String> {
    s.parse::<IpAddr>()
        .ok()
        .filter(|ip| f.accepts(*ip))
        .ok_or_else(|| {
            format!(
                "Enter a valid {} address.",
                if f == Family::V4 { "IPv4" } else { "IPv6" }
            )
        })
}
pub fn parse_cidr(s: &str, f: Family) -> Result<(IpAddr, u32), String> {
    let (ip, p) = s
        .split_once('/')
        .ok_or("Enter an address with a CIDR prefix, such as 192.0.2.10/24 or 2001:db8::10/64.")?;
    let ip = parse_ip(ip, f)?;
    let prefix = p
        .parse::<u32>()
        .ok()
        .filter(|p| *p <= f.max_prefix())
        .ok_or("The CIDR prefix is outside this address family's range.")?;
    Ok((ip, prefix))
}
fn parse_metric(s: &str) -> Result<Option<u32>, String> {
    if s.is_empty() {
        Ok(None)
    } else {
        s.parse().map(Some).map_err(|_| {
            "Enter a route metric between 0 and 4294967295, or leave it blank for automatic.".into()
        })
    }
}
fn validate_domain(s: &str) -> Result<(), String> {
    let name = s.strip_prefix('~').unwrap_or(s);
    if name == "." {
        return Ok(());
    }
    if name.len() > 253
        || name.is_empty()
        || name
            .trim_end_matches('.')
            .split('.')
            .any(|label| !dbus_util::valid_dns_label(label))
    {
        Err("Enter DNS search domains as names, without a URL or wildcard.".into())
    } else {
        Ok(())
    }
}
pub fn validate_name(s: &str) -> Result<(), String> {
    if s.trim().is_empty() || s.len() > 255 || s.chars().any(char::is_control) {
        Err("Enter a profile name of 1 to 255 bytes without control characters.".into())
    } else {
        Ok(())
    }
}
fn valid_sv(v: &Value) -> bool {
    dbus_util::is_valid_dict(v, "{sv}", |v| {
        matches!(v, Value::Variant(_)) && valid_value(v)
    })
}
fn valid_value(v: &Value) -> bool {
    match v {
        Value::Array { element, items } => items
            .iter()
            .all(|i| i.signature() == *element && valid_value(i)),
        Value::DictEntry(k, v) => valid_value(k) && valid_value(v),
        Value::Struct(v) => v.iter().all(valid_value),
        Value::Variant(v) => valid_value(v),
        Value::Str(s) | Value::ObjectPath(s) | Value::Signature(s) => !s.contains('\0'),
        _ => true,
    }
}
/// The generic transport accepts builder-validated profiles; this adds wire/identity guards.
pub fn validate_settings(s: &Value) -> Result<String, String> {
    if !dbus_util::is_valid_dict(s, "{sa{sv}}", valid_sv) {
        return Err("The profile settings have an invalid wire type.".into());
    }
    let c = s
        .entry("connection")
        .ok_or("The profile has no connection settings.")?;
    validate_name(&nm::text(c, "id"))?;
    let uuid = nm::text(c, "uuid");
    if !dbus_util::uuid_valid(&uuid) || nm::text(c, "type").is_empty() {
        return Err("The profile needs a valid UUID and connection type.".into());
    }
    Ok(uuid)
}
/// Pure constructors take a fresh UUID supplied by the caller; no secret enters a log or summary.
pub fn ethernet(name: &str, uuid: &str, interface: &str) -> Result<Value, String> {
    validate_name(name)?;
    validate_interface(interface)?;
    let auto = || dbus_util::props([("method", Value::Str("auto".into()))]);
    let s = dbus_util::sections([
        (
            "connection",
            dbus_util::props([
                ("id", Value::Str(name.into())),
                ("uuid", Value::Str(uuid.into())),
                ("type", Value::Str("802-3-ethernet".into())),
                ("interface-name", Value::Str(interface.into())),
                ("autoconnect", Value::Bool(false)),
            ]),
        ),
        ("802-3-ethernet", Value::empty_options()),
        ("ipv4", auto()),
        ("ipv6", auto()),
    ]);
    validate_settings(&s)?;
    Ok(s)
}
pub fn personal_wifi(
    name: &str,
    uuid: &str,
    ssid: &[u8],
    hidden: bool,
    security: super::model::Security,
    secret: &super::enterprise::Secret,
) -> Result<Value, String> {
    use super::model::Security;
    validate_name(name)?;
    if ssid.is_empty() || ssid.len() > 32 {
        return Err("Enter a Wi-Fi name of 1 to 32 bytes.".into());
    }
    match security{Security::Wpa|Security::Wpa2 if !((8..=63).contains(&secret.0.len())||secret.0.len()==64&&secret.0.bytes().all(|c|c.is_ascii_hexdigit()))=>return Err("Enter a WPA passphrase of 8 to 63 bytes, or a 64 digit hexadecimal key.".into()),Security::Wpa3 if secret.0.is_empty()||secret.0.len()>63=>return Err("Enter a WPA3 passphrase of 1 to 63 bytes.".into()),Security::Wep|Security::Enterprise=>return Err("Use the existing enterprise setup for enterprise Wi-Fi; this constructor supports personal or open Wi-Fi.".into()),_=>{}}
    let mut s = nm::wireless_connection(name, ssid, security, &secret.0);
    dbus_util::update_section_props(
        &mut s,
        "connection",
        [
            ("uuid", Value::Str(uuid.into())),
            ("autoconnect", Value::Bool(false)),
        ],
    );
    dbus_util::update_section_props(
        &mut s,
        "802-11-wireless",
        [
            ("hidden", Value::Bool(hidden)),
            ("mode", Value::Str("infrastructure".into())),
        ],
    );
    for f in [Family::V4, Family::V6] {
        replace(
            &mut s,
            f.section(),
            dbus_util::props([("method", Value::Str("auto".into()))]),
            false,
        );
    }
    validate_settings(&s)?;
    Ok(s)
}
fn validate_interface(s: &str) -> Result<(), String> {
    if s.is_empty()
        || s.len() > 15
        || s == "."
        || s == ".."
        || s.bytes()
            .any(|c| c == b'/' || c == b':' || c.is_ascii_whitespace() || c.is_ascii_control())
    {
        Err("Enter a valid network interface name of 1 to 15 bytes.".into())
    } else {
        Ok(())
    }
}
