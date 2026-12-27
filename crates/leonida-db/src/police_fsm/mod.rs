mod localize;
mod report;

use localize::*;
use report::*;

use leonida_core::i18n::{Locale, Message};
use leonida_core::{
    ChannelDisplayMode, ClothingSnapshot, DeploymentItem, MajorEventBanner, PoliceCaptionTrigger,
    PoliceHudState, PoliceLayoutConfig, PoliceSuspectCard, PoliceVisualState,
};
use serde_json::Value;
use std::collections::BTreeMap;

const MAX_DEPLOYMENTS: usize = 10;
const MAX_THREAT_TAGS: usize = 8;
const MAX_SUSPECTS: usize = 6;

#[derive(Debug, Clone)]
enum VisualSource {
    Standard(Message),
    SuspectedLink { crime_zh: String, crime_en: String },
    Raw(String),
}

impl VisualSource {
    fn render(&self, locale: Locale) -> String {
        match self {
            Self::Standard(msg) => locale.text(*msg).to_owned(),
            Self::SuspectedLink { crime_zh, crime_en } => {
                let name = if locale.is_chinese() {
                    crime_zh.as_str()
                } else {
                    crime_en.as_str()
                };
                if name.is_empty() {
                    locale.text(Message::PoliceSightSuspected).to_owned()
                } else {
                    format!("{} · {name}", locale.text(Message::PoliceSuspectedLink))
                }
            }
            Self::Raw(raw) => raw.clone(),
        }
    }
}

#[derive(Debug, Clone)]
struct LocationRaw {
    values: Value,
    possible: bool,
    historical: bool,
    route_overlay: Option<(Value, bool)>,
}

#[derive(Debug, Clone)]
struct DeploymentEntry {
    unit_key: String,
    unit_label: String,
    stage: String,
    detail: Option<String>,
    age_sec: f32,
    direction: Option<String>,
    remaining_sec: f32,
    is_urgent: bool,
    raw_values: Option<Value>,
    possible: bool,
    assignment_raw: Option<(Value, bool)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ThreatEvidence {
    Possible,
    PossibleDetail,
    Confirmed,
    ConfirmedDetail,
}

#[derive(Debug, Clone)]
enum ThreatTagSource {
    FreeText(String),
    Field {
        values: Value,
        primary: &'static str,
        fallbacks: &'static [&'static str],
        general_armed: bool,
        possible: bool,
    },
}

impl ThreatTagSource {
    fn render(&self, locale: Locale) -> String {
        match self {
            Self::FreeText(raw) => localize_free_text(locale, raw.trim()),
            Self::Field {
                values,
                primary,
                fallbacks,
                general_armed,
                possible,
            } => {
                let label = if *general_armed && !locale.is_chinese() {
                    locale.text(Message::TagArmed).to_owned()
                } else {
                    localized_value(locale, values, primary, fallbacks)
                };
                qualified(locale, &label, *possible)
            }
        }
    }
}

#[derive(Debug, Clone)]
struct ThreatTag {
    text: String,
    source: ThreatTagSource,
    evidence: Option<ThreatEvidence>,
    age_sec: f32,
}

#[derive(Debug, Clone)]
struct SuspectsCountRaw {
    values: Value,
    primary: &'static str,
    fallbacks: &'static [&'static str],
    possible: bool,
}

impl SuspectsCountRaw {
    fn render(&self, locale: Locale) -> String {
        let lbl = localized_value(locale, &self.values, self.primary, self.fallbacks);
        qualified(locale, &lbl, self.possible)
    }
}

#[derive(Debug, Clone)]
enum MajorEventSource {
    Structured {
        values: Value,
        possible: bool,
        witness: bool,
        multiple_officers_down: bool,
    },
    Legacy {
        title: String,
        detail: String,
    },
}

impl MajorEventSource {
    fn render(&self, locale: Locale) -> (String, String) {
        match self {
            Self::Legacy { title, detail } => {
                let t = localize_free_text(locale, title);
                let d = localize_free_text(locale, detail);
                let d = if t == d { String::new() } else { d };
                (t, d)
            }
            Self::Structured {
                values: v,
                possible,
                witness: is_witness,
                multiple_officers_down,
            } => {
                let kind = text_field(v, "kind");
                let raw_label = text_field(v, "label");
                let title = match (kind, raw_label) {
                    ("officer_down", "" | "警员倒地") if *multiple_officers_down => {
                        locale.text(Message::EventMultipleOfficersDown).to_owned()
                    }
                    ("officer_down", "") => locale.text(Message::EventOfficerDown).to_owned(),
                    ("officer_injured", "") => locale.text(Message::EventOfficerInjured).to_owned(),
                    ("officer_killed", "") => locale.text(Message::EventOfficerKilled).to_owned(),
                    ("officer_down", _) if !locale.is_chinese() && contains_cjk(raw_label) => {
                        locale.text(Message::EventOfficerDown).to_owned()
                    }
                    ("officer_injured", _) if !locale.is_chinese() && contains_cjk(raw_label) => {
                        locale.text(Message::EventOfficerInjured).to_owned()
                    }
                    ("officer_killed", _) if !locale.is_chinese() && contains_cjk(raw_label) => {
                        locale.text(Message::EventOfficerKilled).to_owned()
                    }
                    (_, _) => localized_value(locale, v, "label", &["labelEn", "kind"]),
                };
                let detail_raw = [
                    localized_value(locale, v, "detail", &["detailEn"]),
                    localized_value(locale, v, "unit", &["unitEn", "unitKey"]),
                ]
                .into_iter()
                .find(|s| !s.is_empty() && *s != title)
                .unwrap_or_default();
                let witness = locale.text(Message::EventWitnessReport);
                let detail = if *is_witness
                    && !detail_raw.contains(witness)
                    && !detail_raw.contains("报警人")
                    && !detail_raw.contains("報警人")
                {
                    if detail_raw.is_empty() {
                        witness.to_owned()
                    } else {
                        format!("{witness} · {detail_raw}")
                    }
                } else {
                    detail_raw
                };
                let title = qualified(locale, &title, *possible);
                let detail = if title == detail {
                    String::new()
                } else {
                    detail
                };
                (title, detail)
            }
        }
    }
}

#[derive(Debug, Clone)]
struct TrackerReport {
    subject: Option<String>,
    label: String,
    age_sec: f32,
    follows_person: bool,
    possible: bool,
    standard_state: Option<Message>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LocationKind {
    Unit,
    Incident,
    Suspect,
}

impl LocationKind {
    fn of(values: &Value) -> Self {
        match text_field(values, "role") {
            "police_destination" | "unit_destination" | "police_origin" | "roadblock_site" => {
                Self::Unit
            }
            "possible_incident_site" | "incident" | "incident_site" | "officer_casualty_site" => {
                Self::Incident
            }
            _ => Self::Suspect,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct Mobility {
    subject: Option<String>,
    mode: String,
    color: String,
    color_key: String,
    color_raw_label: String,
    modifier: String,
    modifier_raw: Option<Value>,
    model: String,
    model_key: String,
    model_raw: Option<Value>,
    class: String,
    class_key: String,
    class_raw: Option<Value>,
    era: String,
    era_raw: Option<Value>,
    description: String,
    description_raw: Option<Value>,
}

impl Mobility {
    fn on_foot(&self) -> bool {
        matches!(self.mode.as_str(), "foot" | "swimming" | "parachute")
    }

    fn is_empty(&self) -> bool {
        [
            self.mode.as_str(),
            self.color.as_str(),
            self.modifier.as_str(),
            self.era.as_str(),
            self.class.as_str(),
            self.model.as_str(),
            self.description.as_str(),
        ]
        .iter()
        .all(|s| s.is_empty())
    }

    fn relocalize(&mut self, locale: Locale) {
        if !self.color_key.is_empty() || !self.color_raw_label.is_empty() {
            self.color = if locale.is_chinese() {
                if self.color_raw_label.is_empty() || locale == Locale::ZhHant {
                    vehicle_color(locale, &self.color_key)
                        .unwrap_or_else(|| self.color_raw_label.clone())
                } else {
                    self.color_raw_label.clone()
                }
            } else {
                vehicle_color(locale, &self.color_key)
                    .or_else(|| {
                        let clean = localize_free_text(locale, &self.color_raw_label);
                        (!clean.is_empty()).then_some(clean)
                    })
                    .unwrap_or_default()
            };
        }
        if let Some(ref v) = self.model_raw {
            self.model = localized_value(locale, v, "model", &["modelEn", "model_en", "modelKey"]);
        }
        if let Some(ref v) = self.class_raw {
            self.class = localized_value(
                locale,
                v,
                "vehicleClass",
                &["vehicleClassEn", "vehicleClassKey", "classKey"],
            );
        }
        if let Some(ref v) = self.modifier_raw {
            self.modifier = localized_value(locale, v, "modifier", &["modifierEn", "modifierKey"]);
        }
        if let Some(ref v) = self.era_raw {
            self.era = localized_value(locale, v, "era", &["eraEn", "eraKey"]);
        }
        if let Some(ref v) = self.description_raw {
            let d = localized_value(
                locale,
                v,
                "description",
                &["descriptionEn", "description_en", "descriptionKey"],
            );
            self.description = if d.is_empty() {
                localized_value(locale, v, "label", &["labelEn", "label_en", "labelKey"])
            } else {
                d
            };
        }
    }

    fn label(&self, locale: Locale) -> String {
        let mode = match self.mode.as_str() {
            "vehicle" | "car" => locale.text(Message::ModeDriving),
            "motorcycle" | "bicycle" => locale.text(Message::ModeCycling),
            "foot" => locale.text(Message::ModeFoot),
            "boat" | "water" => locale.text(Message::ModeWater),
            "swimming" => locale.text(Message::ModeSwimming),
            "train" => locale.text(Message::ModeTrain),
            "air" | "aircraft" | "airborne" => locale.text(Message::ModeAir),
            "parachute" => locale.text(Message::ModeParachute),
            _ => "",
        };
        let mut parts = Vec::new();
        for part in [
            mode,
            &self.color,
            &self.modifier,
            &self.era,
            &self.class,
            &self.model,
            &self.description,
        ] {
            if !part.is_empty() && !parts.contains(&part) {
                parts.push(part);
            }
        }
        parts.join(" · ")
    }

    fn update(&mut self, values: &Value, replace: bool, locale: Locale) -> Option<bool> {
        let mode = match text_field(values, "mode") {
            "on_foot" => "foot",
            "unknown" => "",
            other => other,
        };
        let vehicle = |m: &str| {
            matches!(
                m,
                "vehicle" | "car" | "motorcycle" | "bicycle" | "boat" | "aircraft" | "train"
            )
        };
        let old = self.mode.as_str();
        let switch = !old.is_empty()
            && !mode.is_empty()
            && mode != old
            && !(mode == "vehicle" && vehicle(old) || old == "vehicle" && vehicle(mode));
        let raw_color_label = text_field(values, "colorLabel");
        let raw_color_key = text_field(values, "colorKey");
        let color = if locale.is_chinese() {
            if raw_color_label.is_empty() || locale == Locale::ZhHant {
                vehicle_color(locale, raw_color_key).unwrap_or_else(|| raw_color_label.to_owned())
            } else {
                raw_color_label.to_owned()
            }
        } else {
            vehicle_color(locale, raw_color_key)
                .or_else(|| {
                    let clean = localize_free_text(locale, raw_color_label);
                    (!clean.is_empty()).then_some(clean)
                })
                .unwrap_or_default()
        };
        let model = localized_value(
            locale,
            values,
            "model",
            &["modelEn", "model_en", "modelKey"],
        );
        let class = localized_value(
            locale,
            values,
            "vehicleClass",
            &["vehicleClassEn", "vehicleClassKey", "classKey"],
        );
        let color_key = first_non_empty(values, &["colorKey", "colorLabel"]).to_lowercase();
        let model_key =
            first_non_empty(values, &["modelKey", "modelEn", "model_en", "model"]).to_lowercase();
        let class_key = first_non_empty(
            values,
            &[
                "vehicleClassKey",
                "classKey",
                "vehicleClassEn",
                "vehicleClass",
            ],
        )
        .to_lowercase();
        let subject = identified_subject(values);
        let conflict = [
            (&self.color_key, color_key.as_str()),
            (&self.model_key, model_key.as_str()),
            (&self.class_key, class_key.as_str()),
        ]
        .iter()
        .any(|(prior, new)| !prior.is_empty() && !new.is_empty() && prior != new);
        let reset = replace
            || switch
            || conflict
            || mode == "foot"
            || different_subject(self.subject.as_deref(), subject);
        let description = {
            let d = localized_value(
                locale,
                values,
                "description",
                &["descriptionEn", "description_en", "descriptionKey"],
            );
            if d.is_empty() {
                localized_value(
                    locale,
                    values,
                    "label",
                    &["labelEn", "label_en", "labelKey"],
                )
            } else {
                d
            }
        };
        let modifier = localized_value(locale, values, "modifier", &["modifierEn", "modifierKey"]);
        let era = localized_value(locale, values, "era", &["eraEn", "eraKey"]);
        if [
            mode,
            color.as_str(),
            model.as_str(),
            class.as_str(),
            description.as_str(),
            modifier.as_str(),
            era.as_str(),
        ]
        .iter()
        .all(|s| s.is_empty())
        {
            return None;
        }
        if reset {
            *self = Self::default();
        }
        if let Some(subject) = subject {
            self.subject = Some(subject.to_owned());
        }
        if !color.is_empty() {
            self.color = color;
            self.color_raw_label = raw_color_label.to_owned();
        }
        if !color_key.is_empty() {
            self.color_key = color_key;
        }
        if !modifier.is_empty() {
            self.modifier = modifier;
            self.modifier_raw = Some(values.clone());
        }
        if !era.is_empty() {
            self.era = era;
            self.era_raw = Some(values.clone());
        }
        if !class.is_empty() {
            self.class = class;
            self.class_raw = Some(values.clone());
        }
        if !class_key.is_empty() {
            self.class_key = class_key;
        }
        if !model.is_empty() {
            self.model = model;
            self.model_raw = Some(values.clone());
        }
        if !model_key.is_empty() {
            self.model_key = model_key;
        }
        if !description.is_empty() {
            self.description = description;
            self.description_raw = Some(values.clone());
        }
        if !mode.is_empty() && !(mode == "vehicle" && vehicle(&self.mode)) {
            mode.clone_into(&mut self.mode);
        }
        Some(reset)
    }
}

#[derive(Debug, Clone, Default)]
struct Suspect {
    subject: String,
    card: PoliceSuspectCard,
    appearance: BTreeMap<String, String>,
    appearance_raw: BTreeMap<String, (String, Option<String>, bool)>,
    clothing_types: BTreeMap<&'static str, String>,
    clothing_raw: BTreeMap<&'static str, (Value, bool)>,
    age_sec: f32,
}

#[derive(Debug, Clone)]
pub struct PoliceDispatchFsm {
    cfg: PoliceLayoutConfig,
    locale: Locale,
    wanted_level: u8,
    visual_state: PoliceVisualState,
    visual_headline: String,
    visual_source: Option<VisualSource>,
    candidate: bool,
    visual_age_sec: f32,
    mobility: Mobility,
    mobility_text: Option<String>,
    candidate_vehicle: bool,
    mobility_age_sec: f32,
    location_text: Option<String>,
    location_site: Option<String>,
    location_raw: Option<LocationRaw>,
    location_kind: LocationKind,
    location_possible: bool,
    location_age_sec: f32,
    tracker: Option<TrackerReport>,
    threat_tags: Vec<ThreatTag>,
    suspects_count_label: Option<String>,
    suspects_count_raw: Option<SuspectsCountRaw>,
    suspects: Vec<Suspect>,
    multiple_people: bool,
    count_age_sec: f32,
    deployments: Vec<DeploymentEntry>,
    major_event_title: String,
    major_event_detail: String,
    major_event_source: Option<MajorEventSource>,
    major_event_remaining_sec: f32,
    caption_source: String,
    caption_translated: String,
    caption_remaining_sec: f32,
    report_age_sec: f32,
}

impl Default for PoliceDispatchFsm {
    fn default() -> Self {
        Self::new(PoliceLayoutConfig::default())
    }
}

impl PoliceDispatchFsm {
    pub fn new(cfg: PoliceLayoutConfig) -> Self {
        Self::with_locale(cfg, Locale::ZhHans)
    }

    pub fn with_locale(cfg: PoliceLayoutConfig, locale: Locale) -> Self {
        Self {
            cfg,
            locale,
            wanted_level: 0,
            visual_state: PoliceVisualState::None,
            visual_headline: String::new(),
            visual_source: None,
            candidate: false,
            visual_age_sec: 0.0,
            mobility: Mobility::default(),
            mobility_text: None,
            candidate_vehicle: false,
            mobility_age_sec: 0.0,
            location_text: None,
            location_site: None,
            location_raw: None,
            location_kind: LocationKind::Suspect,
            location_possible: false,
            location_age_sec: 0.0,
            tracker: None,
            threat_tags: Vec::new(),
            suspects_count_label: None,
            suspects_count_raw: None,
            suspects: Vec::new(),
            multiple_people: false,
            count_age_sec: 0.0,
            deployments: Vec::new(),
            major_event_title: String::new(),
            major_event_detail: String::new(),
            major_event_source: None,
            major_event_remaining_sec: 0.0,
            caption_source: String::new(),
            caption_translated: String::new(),
            caption_remaining_sec: 0.0,
            report_age_sec: 0.0,
        }
    }

    pub fn set_locale(&mut self, locale: Locale) {
        if self.locale == locale {
            return;
        }
        self.locale = locale;
        self.relocalize_cached();
    }

    fn relocalize_cached(&mut self) {
        let locale = self.locale;
        if let Some(ref src) = self.visual_source {
            self.visual_headline = src.render(locale);
        }
        if !self.mobility.is_empty() {
            self.mobility.relocalize(locale);
            let text = self.mobility.label(locale);
            self.mobility_text =
                (!text.is_empty()).then(|| qualified(locale, &text, self.candidate_vehicle));
        }
        if let Some(ref raw) = self.location_raw {
            let site = localized_value(
                locale,
                &raw.values,
                "place",
                &["placeEn", "place_en", "placeKey", "areaKey"],
            );
            let place = place_text(locale, &raw.values);
            if !place.is_empty() {
                self.location_site = (self.location_kind == LocationKind::Suspect
                    && !site.is_empty())
                .then(|| location_report(locale, &raw.values, &site, raw.possible, raw.historical));
                if let Some((ref route_vals, route_possible)) = raw.route_overlay {
                    let route_place = place_text(locale, route_vals);
                    if let (Some(ref prior), false) = (&self.location_site, route_place.is_empty())
                    {
                        self.location_text = Some(format!(
                            "{prior} · {}",
                            qualified(locale, &route_place, route_possible)
                        ));
                    } else {
                        self.location_text = Some(location_report(
                            locale,
                            &raw.values,
                            &place,
                            raw.possible,
                            raw.historical,
                        ));
                    }
                } else {
                    self.location_text = Some(location_report(
                        locale,
                        &raw.values,
                        &place,
                        raw.possible,
                        raw.historical,
                    ));
                }
            }
        }
        if let Some(ref mut tracker) = self.tracker {
            if let Some(msg) = tracker.standard_state {
                tracker.label = qualified(locale, locale.text(msg), tracker.possible);
            }
        }
        for tag in &mut self.threat_tags {
            tag.text = tag.source.render(locale);
        }
        if let Some(ref raw) = self.suspects_count_raw {
            let rendered = raw.render(locale);
            self.suspects_count_label = (!rendered.is_empty()).then_some(rendered);
        }
        if let Some(ref src) = self.major_event_source {
            let (title, detail) = src.render(locale);
            self.major_event_title = title;
            self.major_event_detail = detail;
        }
        for d in &mut self.deployments {
            if let Some(ref v) = d.raw_values {
                let unit = localized_value(locale, v, "unit", &["unitEn", "unitKey"]);
                if !unit.is_empty() {
                    d.unit_label = unit;
                }
                let direction = {
                    let dir =
                        localized_value(locale, v, "direction", &["directionEn", "directionKey"]);
                    (!dir.is_empty()).then_some(dir)
                };
                d.direction = direction.or_else(|| {
                    d.assignment_raw
                        .as_ref()
                        .and_then(|(av, ap)| format_assignment_place(locale, av, *ap))
                });
                let mut detail = {
                    let lbl = localized_value(locale, v, "label", &["labelEn", "labelKey"]);
                    (!lbl.is_empty() && lbl != d.unit_label).then_some(lbl)
                };
                if d.possible && !matches!(d.stage.as_str(), "expected" | "requested") {
                    let fallback = deployment_label(locale, &d.stage);
                    detail = Some(qualified(
                        locale,
                        detail.as_deref().unwrap_or(fallback.as_ref()),
                        true,
                    ));
                }
                d.detail = detail;
            }
        }
        for person in &mut self.suspects {
            person.relocalize(locale);
        }
    }

    pub fn locale(&self) -> Locale {
        self.locale
    }

    pub fn set_config(&mut self, cfg: PoliceLayoutConfig) {
        if self.wanted_level == 0 && self.cfg.caption_trigger != cfg.caption_trigger {
            self.clear_caption();
        }
        if self.major_event_remaining_sec > 0.0
            && self.cfg.major_event_duration_sec != cfg.major_event_duration_sec
        {
            let elapsed = self.cfg.major_event_duration_sec - self.major_event_remaining_sec;
            self.major_event_remaining_sec = (cfg.major_event_duration_sec - elapsed).max(0.0);
        }
        self.cfg = cfg;
    }

    /// End a pursuit immediately without interrupting subsequent ambient radio calls.
    pub fn set_wanted_level(&mut self, wanted_level: u8) {
        if self.wanted_level > 0 && wanted_level == 0 {
            self.clear();
        }
        self.wanted_level = wanted_level;
    }

    fn clear_visual(&mut self) {
        self.visual_state = PoliceVisualState::None;
        self.visual_headline.clear();
        self.visual_source = None;
        self.visual_age_sec = 0.0;
        self.candidate = false;
    }

    fn clear_mobility(&mut self) {
        self.mobility = Mobility::default();
        self.mobility_text = None;
        self.candidate_vehicle = false;
        self.mobility_age_sec = 0.0;
    }

    fn clear_vehicle_tracker(&mut self) {
        if self
            .tracker
            .as_ref()
            .is_some_and(|tracker| !tracker.follows_person)
        {
            self.tracker = None;
        }
    }

    fn retract_mobility(&mut self, values: &Value) {
        let subject = identified_subject(values);
        if !different_subject(self.mobility.subject.as_deref(), subject) {
            self.clear_mobility();
        }
        if !different_subject(
            self.tracker.as_ref().and_then(|t| t.subject.as_deref()),
            subject,
        ) {
            self.clear_vehicle_tracker();
        }
    }

    fn clear_location(&mut self) {
        self.location_text = None;
        self.location_site = None;
        self.location_raw = None;
        self.location_age_sec = 0.0;
        self.location_possible = false;
        self.location_kind = LocationKind::Suspect;
    }

    fn clear_status(&mut self) {
        self.clear_visual();
        self.clear_mobility();
        self.clear_location();
        self.tracker = None;
        self.threat_tags.clear();
        self.suspects_count_label = None;
        self.suspects_count_raw = None;
        self.suspects.clear();
        self.multiple_people = false;
        self.count_age_sec = 0.0;
        self.deployments.clear();
    }

    fn clear_event(&mut self) {
        self.major_event_title.clear();
        self.major_event_detail.clear();
        self.major_event_source = None;
        self.major_event_remaining_sec = 0.0;
    }

    fn clear_tactical(&mut self) {
        self.clear_status();
        self.clear_event();
        self.report_age_sec = 0.0;
    }

    pub fn clear(&mut self) {
        self.clear_tactical();
        self.clear_caption();
    }

    pub fn clear_caption(&mut self) {
        self.caption_source.clear();
        self.caption_translated.clear();
        self.caption_remaining_sec = 0.0;
    }

    /// Advance timers by `dt_sec`.
    pub fn tick(&mut self, dt_sec: f32) {
        if !dt_sec.is_finite() || dt_sec <= 0.0 {
            return;
        }
        let keep = self.cfg.keep_intel_until_clear;
        if self.wanted_level > 0 {
            self.report_age_sec += dt_sec;
        }
        if !keep && self.report_age_sec >= self.cfg.status_idle_timeout_sec {
            self.clear_status();
        }

        if self.visual_state != PoliceVisualState::None {
            self.visual_age_sec += dt_sec;
            if !keep && self.visual_age_sec >= self.cfg.fact_expire_sec {
                self.clear_visual();
            }
        }

        if self.mobility_text.is_some() {
            self.mobility_age_sec += dt_sec;
            if !keep && self.mobility_age_sec >= self.cfg.fact_expire_sec {
                self.clear_mobility();
            }
        }

        if self.location_text.is_some() {
            self.location_age_sec += dt_sec;
            if !keep && self.location_age_sec >= self.cfg.fact_expire_sec {
                self.clear_location();
            }
        }

        if let Some(tracker) = &mut self.tracker {
            tracker.age_sec += dt_sec;
            if !keep && tracker.age_sec >= self.cfg.fact_expire_sec {
                self.tracker = None;
            }
        }

        self.threat_tags.retain_mut(|tag| {
            tag.age_sec += dt_sec;
            keep || tag.age_sec < self.cfg.fact_expire_sec
        });

        let suspects_before = self.suspects.len();
        self.suspects.retain_mut(|person| {
            person.age_sec += dt_sec;
            keep || person.age_sec < self.cfg.fact_expire_sec
        });
        if suspects_before > 1 && self.suspects.len() <= 1 {
            self.multiple_people = false;
        }
        if self.suspects_count_label.is_some() || self.suspects_count_raw.is_some() {
            self.count_age_sec += dt_sec;
            if !keep && self.count_age_sec >= self.cfg.fact_expire_sec {
                self.suspects_count_label = None;
                self.suspects_count_raw = None;
            }
        }

        self.deployments.retain_mut(|d| {
            d.age_sec += dt_sec;
            d.remaining_sec = (d.remaining_sec - dt_sec).max(0.0);
            keep || d.remaining_sec > 0.0
        });
        self.prune_deployments();

        if self.major_event_remaining_sec > 0.0 {
            self.major_event_remaining_sec = (self.major_event_remaining_sec - dt_sec).max(0.0);
        }

        if self.caption_remaining_sec > 0.0 {
            self.caption_remaining_sec = (self.caption_remaining_sec - dt_sec).max(0.0);
            if self.caption_remaining_sec == 0.0 {
                self.clear_caption();
            }
        }
    }

    pub fn set_caption(&mut self, source: &str, translated: &str, remaining_sec: f32) {
        let src = source.trim();
        let zh = translated.trim();
        if remaining_sec.is_finite() && remaining_sec > 0.0 && (!src.is_empty() || !zh.is_empty()) {
            if self.caption_source != src {
                src.clone_into(&mut self.caption_source);
            }
            if self.caption_translated != zh {
                zh.clone_into(&mut self.caption_translated);
            }
            self.caption_remaining_sec = remaining_sec;
        }
    }

    /// Apply a `ui_annotation` JSON payload (from `police-metadata.sqlite` or live dispatch event)
    /// plus optional subtitle caption text and duration.
    pub fn apply_annotation(
        &mut self,
        ui_annotation_json: &str,
        caption_source: Option<&str>,
        caption_translated: Option<&str>,
        caption_duration_sec: f32,
    ) {
        if self.wanted_level == 0 && self.cfg.caption_trigger != PoliceCaptionTrigger::Always {
            return;
        }
        self.set_caption(
            caption_source.unwrap_or_default(),
            caption_translated.unwrap_or_default(),
            caption_duration_sec.max(1.5),
        );
        if self.wanted_level == 0 {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(ui_annotation_json) else {
            return;
        };

        // Support both full `audio_metadata.metadata_json` wrapper (`{ "ui_annotation": { "effects": [...] } }`)
        // and direct `ui_annotation` / legacy flat JSON payloads.
        let document = &v;
        let v = document.get("ui_annotation").unwrap_or(document);
        if v["ui_relevance"]
            .as_str()
            .is_some_and(|kind| kind != "update")
            || v["review_status"]
                .as_str()
                .is_some_and(|status| status != "accepted")
        {
            return;
        }
        if let Some(effects) = v.get("effects").and_then(|x| x.as_array()) {
            let report = VerifiedReport::new(document);
            let effects = if effects.is_empty() {
                report
                    .and_then(VerifiedReport::contextual_effects)
                    .unwrap_or_default()
            } else {
                effects
            };
            if !effects.is_empty() {
                self.apply_structured_effects(effects, report);
            }
            return;
        }

        if v.get("clear").and_then(|x| x.as_bool()) == Some(true) {
            self.clear_tactical();
            return;
        }
        if let Some(vis) = v.get("visual") {
            let headline = localized_value(self.locale, vis, "headline", &["headlineEn"]);
            let state = match text_field(vis, "state") {
                "confirmed" | "visual_confirmed" => Some(PoliceVisualState::VisualConfirmed),
                "lost" | "visual_lost" => Some(PoliceVisualState::VisualLost),
                "searching" if !headline.is_empty() => Some(PoliceVisualState::Searching),
                _ => None,
            };
            if let Some(state) = state {
                self.candidate = false;
                self.visual_state = state;
                self.visual_age_sec = 0.0;
                self.report_age_sec = 0.0;
                self.visual_headline = headline.clone();
                self.visual_source = Some(VisualSource::Raw(headline));
            }
        }

        let mob = localized_value(self.locale, v, "mobility", &["mobilityEn"]);
        if !mob.is_empty() {
            self.clear_mobility();
            self.mobility_text = Some(mob);
            self.report_age_sec = 0.0;
        }

        let loc = localized_value(self.locale, v, "location", &["locationEn"]);
        if !loc.is_empty() {
            self.clear_location();
            self.location_text = Some(loc);
            self.report_age_sec = 0.0;
        }

        if let Some(tags) = v.get("threat_tags").and_then(|x| x.as_array()) {
            for t in tags.iter().filter_map(|x| x.as_str()) {
                let raw = t.trim().to_owned();
                let clean = localize_free_text(self.locale, &raw);
                self.record_threat(clean, ThreatTagSource::FreeText(raw), None);
            }
        }

        let cnt_raw = SuspectsCountRaw {
            values: v.clone(),
            primary: "suspects_count_label",
            fallbacks: &["suspects_count_en"],
            possible: false,
        };
        let cnt = cnt_raw.render(self.locale);
        if !cnt.is_empty() {
            self.suspects_count_label = Some(cnt);
            self.suspects_count_raw = Some(cnt_raw);
            self.report_age_sec = 0.0;
            self.count_age_sec = 0.0;
        }

        if let Some(arr) = v.get("suspects").and_then(|x| x.as_array()) {
            let people: Vec<_> = arr
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let clothing = s.get("clothing").map(parse_clothing).unwrap_or_default();
                    let card = PoliceSuspectCard {
                        label: s
                            .get("label")
                            .and_then(|x| x.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        appearance: s
                            .get("appearance")
                            .and_then(|x| x.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        clothing,
                    };
                    Suspect {
                        subject: format!("legacy_{i}"),
                        card,
                        ..Default::default()
                    }
                })
                .filter(|person| {
                    !person.card.label.trim().is_empty() || !empty_suspect(&person.card)
                })
                .collect();
            if !people.is_empty() {
                self.suspects = people;
                self.prune_suspects();
                self.multiple_people = self.suspects.len() > 1;
                self.report_age_sec = 0.0;
            }
        }

        if let Some(deps) = v.get("deployments").and_then(|x| x.as_array()) {
            for d in deps {
                let unit = d
                    .get("unit_label")
                    .and_then(|x| x.as_str())
                    .unwrap_or_default()
                    .to_string();
                let stage = d
                    .get("stage_label")
                    .and_then(|x| x.as_str())
                    .unwrap_or_default()
                    .to_string();
                let direction = d
                    .get("direction")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string());
                let is_urgent = d
                    .get("is_urgent")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false)
                    || is_urgent_unit(&unit);

                self.record_deployment(
                    unit.clone(),
                    unit,
                    stage,
                    None,
                    direction,
                    is_urgent,
                    None,
                    false,
                    None,
                );
            }
        }

        if let Some(me) = v.get("major_event") {
            let title = me.get("title").and_then(|x| x.as_str()).unwrap_or_default();
            let detail = me
                .get("detail")
                .and_then(|x| x.as_str())
                .unwrap_or_default();
            let source = MajorEventSource::Legacy {
                title: title.trim().to_owned(),
                detail: detail.trim().to_owned(),
            };
            self.show_event(title, detail, source);
        }
    }

    fn show_event(&mut self, title: &str, detail: &str, source: MajorEventSource) {
        let title = title.trim();
        let detail = detail.trim();
        let detail = if title == detail { "" } else { detail };
        if (title.is_empty() && detail.is_empty())
            || (self.major_event_remaining_sec > 0.0
                && self.major_event_title == title
                && self.major_event_detail == detail)
        {
            return;
        }
        self.report_age_sec = 0.0;
        self.major_event_title = title.to_owned();
        self.major_event_detail = detail.to_owned();
        self.major_event_source = Some(source);
        self.major_event_remaining_sec = self.cfg.major_event_duration_sec;
    }

    fn record_threat(
        &mut self,
        text: String,
        source: ThreatTagSource,
        evidence: Option<ThreatEvidence>,
    ) {
        if text.is_empty() {
            return;
        }
        if let Some(rank) = evidence {
            if self.threat_tags.iter().any(|tag| tag.evidence > Some(rank)) {
                return;
            }
            self.threat_tags
                .retain(|tag| tag.evidence.is_none_or(|level| level >= rank));
        }
        self.report_age_sec = 0.0;
        if let Some(old) = self.threat_tags.iter_mut().find(|tag| tag.text == text) {
            old.age_sec = 0.0;
            old.source = source;
            old.evidence = evidence.or(old.evidence);
        } else {
            self.threat_tags.push(ThreatTag {
                text,
                source,
                evidence,
                age_sec: 0.0,
            });
            self.prune_threat_tags();
        }
    }

    fn prune_threat_tags(&mut self) {
        while self.threat_tags.len() > MAX_THREAT_TAGS {
            if let Some((idx, _)) = self
                .threat_tags
                .iter()
                .enumerate()
                .max_by(|(i, a), (j, b)| a.age_sec.total_cmp(&b.age_sec).then_with(|| j.cmp(i)))
            {
                self.threat_tags.remove(idx);
            } else {
                break;
            }
        }
    }

    fn prune_suspects(&mut self) {
        while self.suspects.len() > MAX_SUSPECTS {
            if let Some((idx, _)) = self
                .suspects
                .iter()
                .enumerate()
                .max_by(|(i, a), (j, b)| a.age_sec.total_cmp(&b.age_sec).then_with(|| j.cmp(i)))
            {
                self.suspects.remove(idx);
            } else {
                break;
            }
        }
    }

    fn prune_deployments(&mut self) {
        while self.deployments.len() > MAX_DEPLOYMENTS {
            let victim = self
                .deployments
                .iter()
                .enumerate()
                .filter(|(_, d)| !d.is_urgent && d.remaining_sec == 0.0)
                .max_by(|(i, a), (j, b)| a.age_sec.total_cmp(&b.age_sec).then_with(|| j.cmp(i)))
                .or_else(|| {
                    self.deployments
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| !d.is_urgent)
                        .max_by(|(i, a), (j, b)| {
                            a.age_sec.total_cmp(&b.age_sec).then_with(|| j.cmp(i))
                        })
                })
                .or_else(|| {
                    self.deployments
                        .iter()
                        .enumerate()
                        .max_by(|(i, a), (j, b)| {
                            a.age_sec.total_cmp(&b.age_sec).then_with(|| j.cmp(i))
                        })
                })
                .map(|(idx, _)| idx);
            if let Some(idx) = victim {
                self.deployments.remove(idx);
            } else {
                break;
            }
        }
    }

    fn update_threat(&mut self, values: &Value, possible: bool) {
        let possible = possible || values["certainty"] == "suspected";
        let raw_label = text_field(values, "label");
        let general = matches!(
            raw_label,
            "武装嫌犯" | "可能携带武器" | "确认持械" | "持械人员"
        );
        let label = if general && !self.locale.is_chinese() {
            self.locale.text(Message::TagArmed).to_owned()
        } else {
            localized_value(self.locale, values, "label", &["labelEn", "labelKey"])
        };
        let class = localized_value(
            self.locale,
            values,
            "weaponClass",
            &["weaponClassEn", "weaponClassKey"],
        );
        let description = localized_value(
            self.locale,
            values,
            "description",
            &["descriptionEn", "descriptionKey"],
        );
        let details = [
            (
                class.as_str(),
                "weaponClass",
                &["weaponClassEn", "weaponClassKey"][..],
            ),
            (
                description.as_str(),
                "description",
                &["descriptionEn", "descriptionKey"][..],
            ),
        ];
        if !general || details.iter().all(|(d, _, _)| d.is_empty() || *d == label) {
            let rank = if possible {
                ThreatEvidence::Possible
            } else {
                ThreatEvidence::Confirmed
            };
            self.record_threat(
                qualified(self.locale, &label, possible),
                ThreatTagSource::Field {
                    values: values.clone(),
                    primary: "label",
                    fallbacks: &["labelEn", "labelKey"],
                    general_armed: general,
                    possible,
                },
                general.then_some(rank),
            );
        }
        for (detail, primary, fallbacks) in details {
            if detail.is_empty() || detail == label {
                continue;
            }
            let rank = if possible {
                ThreatEvidence::PossibleDetail
            } else {
                ThreatEvidence::ConfirmedDetail
            };
            self.record_threat(
                qualified(self.locale, detail, possible),
                ThreatTagSource::Field {
                    values: values.clone(),
                    primary,
                    fallbacks,
                    general_armed: false,
                    possible,
                },
                (general || !class.is_empty()).then_some(rank),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_deployment(
        &mut self,
        unit_key: String,
        unit: String,
        stage: String,
        detail: Option<String>,
        direction: Option<String>,
        is_urgent: bool,
        raw_values: Option<Value>,
        possible: bool,
        assignment_raw: Option<(Value, bool)>,
    ) {
        if unit.trim().is_empty() {
            return;
        }
        let unit_key = if unit_key.trim().is_empty() {
            unit.clone()
        } else {
            unit_key
        };
        let lifetime = self.cfg.deployment_duration_sec;
        if let Some(existing) = self.deployments.iter_mut().find(|e| e.unit_key == unit_key) {
            if matches!(
                stage.as_str(),
                "requested" | "ordered" | "authorized" | "expected"
            ) && matches!(
                existing.stage.as_str(),
                "dispatched" | "en_route" | "arriving" | "on_scene" | "deploying" | "deployed"
            ) {
                return;
            }
            existing.unit_label = unit;
            if direction.is_some() || existing.stage != stage {
                existing.direction = direction;
                existing.assignment_raw = assignment_raw;
            }
            existing.detail = detail;
            existing.stage = stage;
            existing.is_urgent = is_urgent;
            existing.age_sec = 0.0;
            existing.remaining_sec = lifetime;
            existing.raw_values = raw_values;
            existing.possible = possible;
        } else {
            self.deployments.push(DeploymentEntry {
                unit_key,
                unit_label: unit,
                stage,
                detail,
                direction,
                age_sec: 0.0,
                remaining_sec: lifetime,
                is_urgent,
                raw_values,
                possible,
                assignment_raw,
            });
            self.prune_deployments();
        }
        self.report_age_sec = 0.0;
    }

    fn apply_structured_effects(&mut self, effects: &[Value], report: Option<VerifiedReport<'_>>) {
        let locale = self.locale;
        let assignment_raw = assignment_location_raw(effects);
        let assignment = assignment_raw
            .as_ref()
            .and_then(|(v, p)| format_assignment_place(locale, v, *p));
        let mut tracker_updated = false;
        let mut reported_vehicle_subject = None;
        let sole_subject = self.sole_subject(effects);
        for eff in effects {
            let target = eff
                .get("target")
                .and_then(|x| x.as_str())
                .unwrap_or_default();
            let op = operation(eff);
            let vals = eff.get("values");
            let qualifiers = &eff["qualifiers"];
            let possible = qualifiers["certainty"] == "possible";
            let historical = qualifiers["time_scope"] == "historical";
            if (op == "clear" && qualifiers["time_scope"] == "future")
                || ((op == "clear" || target == "wantedPhase") && (historical || possible))
                || (matches!(target, "visual" | "majorEvent" | "threat") && historical)
            {
                continue;
            }
            if (qualifiers["time_scope"] == "future" && target != "deployment")
                || (matches!(
                    target,
                    "appearance"
                        | "clothing"
                        | "suspects"
                        | "mobility"
                        | "threat"
                        | "tracker"
                        | "visual"
                ) && !suspect_fact(eff))
            {
                continue;
            }

            match target {
                "clear" if op == "clear" => {
                    let values = &eff["values"];
                    if text_field(values, "reference").starts_with("speaker_") {
                        continue;
                    }
                    let scope = &values["scope"];
                    let scopes = scope
                        .as_array()
                        .map_or(std::slice::from_ref(scope), Vec::as_slice);
                    if values["all"] == true
                        || scopes.iter().any(|v| {
                            matches!(v.as_str(), Some("all" | "pursuit" | "all_police_hud"))
                        })
                    {
                        self.clear_tactical();
                        return;
                    }
                    self.retract(values, scopes, sole_subject.as_deref());
                }
                "tracker" => {
                    if op == "clear" {
                        self.tracker = None;
                        continue;
                    }
                    if historical
                        || (possible
                            && self.tracker.as_ref().is_some_and(|prior| {
                                !prior.possible && prior.age_sec < self.cfg.fact_expire_sec
                            }))
                    {
                        continue;
                    }
                    let values = &eff["values"];
                    let (label, standard_state) = {
                        let raw =
                            localized_value(locale, values, "label", &["labelEn", "labelKey"]);
                        if raw.is_empty() {
                            let msg = match text_field(values, "state") {
                                "lost" => Message::TrackerLost,
                                "restored" => Message::TrackerRestored,
                                "active" => Message::TrackerActive,
                                _ => continue,
                            };
                            (locale.text(msg).to_owned(), Some(msg))
                        } else {
                            (raw, None)
                        }
                    };
                    let follows_person = match text_field(values, "trackedObject") {
                        "person" | "suspect" => true,
                        "" => self.tracker.as_ref().is_some_and(|old| old.follows_person),
                        _ => false,
                    };
                    self.tracker = Some(TrackerReport {
                        subject: identified_subject(values)
                            .or(reported_vehicle_subject)
                            .map(str::to_owned),
                        label: qualified(locale, &label, possible),
                        age_sec: 0.0,
                        follows_person,
                        possible,
                        standard_state,
                    });
                    self.report_age_sec = 0.0;
                    tracker_updated = true;
                }
                "visual" => {
                    if op == "clear" {
                        self.clear_visual();
                    } else if let Some(st) =
                        vals.and_then(|v| v.get("state")).and_then(|x| x.as_str())
                    {
                        if possible && matches!(st, "lost" | "visual_lost") {
                            continue;
                        }
                        let st = if possible
                            && matches!(
                                st,
                                "visual"
                                    | "regained"
                                    | "confirmed"
                                    | "sighted"
                                    | "visual_confirmed"
                                    | "locked"
                                    | "reported"
                            ) {
                            "suspected"
                        } else {
                            st
                        };
                        let candidate = matches!(st, "reported" | "suspected");
                        if candidate
                            && self.visual_age_sec < self.cfg.fact_expire_sec
                            && matches!(
                                self.visual_state,
                                PoliceVisualState::VisualConfirmed | PoliceVisualState::VisualLost
                            )
                        {
                            continue;
                        }
                        let (next_state, headline_msg) = match st {
                            "visual" | "regained" | "confirmed" | "sighted"
                            | "visual_confirmed" | "locked" => (
                                PoliceVisualState::VisualConfirmed,
                                Message::PoliceSightConfirmed,
                            ),
                            "lost" | "visual_lost" => (
                                PoliceVisualState::VisualLost,
                                Message::PoliceSightLostCompact,
                            ),
                            "reported" => {
                                (PoliceVisualState::Searching, Message::PoliceSightReported)
                            }
                            "suspected" => {
                                (PoliceVisualState::Searching, Message::PoliceSightSuspected)
                            }
                            _ => continue,
                        };
                        self.candidate = candidate;
                        self.report_age_sec = 0.0;
                        self.visual_state = next_state;
                        let source = if st == "suspected" {
                            report
                                .and_then(VerifiedReport::suspected_incident_crime)
                                .map(|(crime_zh, crime_en)| VisualSource::SuspectedLink {
                                    crime_zh,
                                    crime_en,
                                })
                                .unwrap_or(VisualSource::Standard(headline_msg))
                        } else {
                            VisualSource::Standard(headline_msg)
                        };
                        self.visual_headline = source.render(locale);
                        self.visual_source = Some(source);
                        self.visual_age_sec = 0.0;
                    }
                }
                "location" => {
                    if op == "clear" {
                        self.clear_location();
                    } else if let Some(v) = vals {
                        let kind = LocationKind::of(v);
                        let possible = possible
                            || matches!(
                                text_field(v, "role"),
                                "possible_sighting" | "possible_incident_site"
                            );
                        if (kind == LocationKind::Unit && (assignment.is_some() || historical))
                            || (self.location_text.is_some()
                                && (historical
                                    || kind < self.location_kind
                                    || (kind == self.location_kind
                                        && possible
                                        && !self.location_possible
                                        && self.location_age_sec < self.cfg.fact_expire_sec)))
                        {
                            continue;
                        }
                        let site = localized_value(
                            locale,
                            v,
                            "place",
                            &["placeEn", "place_en", "placeKey", "areaKey"],
                        );
                        let place = place_text(locale, v);
                        if place.is_empty() {
                            continue;
                        }
                        if site.is_empty()
                            && matches!(
                                text_field(v, "role"),
                                "route" | "lane" | "suspect_travel_direction"
                            )
                        {
                            if let Some(prior) = &self.location_site {
                                self.location_text = Some(format!(
                                    "{prior} · {}",
                                    qualified(locale, &place, possible)
                                ));
                                if let Some(ref mut raw) = self.location_raw {
                                    raw.route_overlay = Some((v.clone(), possible));
                                }
                                self.report_age_sec = 0.0;
                                continue;
                            }
                        }
                        self.location_site = (kind == LocationKind::Suspect && !site.is_empty())
                            .then(|| location_report(locale, v, &site, possible, historical));
                        self.location_text =
                            Some(location_report(locale, v, &place, possible, historical));
                        self.location_raw = Some(LocationRaw {
                            values: v.clone(),
                            possible,
                            historical,
                            route_overlay: None,
                        });
                        self.location_age_sec = 0.0;
                        self.location_possible = possible;
                        self.location_kind = kind;
                        self.report_age_sec = 0.0;
                    }
                }
                "mobility" => {
                    if op == "clear" {
                        self.retract_mobility(&eff["values"]);
                    } else if let Some(v) = vals {
                        if self.mobility_text.is_some()
                            && (historical
                                || (possible
                                    && !self.candidate_vehicle
                                    && self.mobility_age_sec < self.cfg.fact_expire_sec))
                        {
                            continue;
                        }
                        let replace = op == "replace" || v["newVehicle"] == true;
                        let evidence_changed =
                            self.mobility_text.is_some() && self.candidate_vehicle != possible;
                        let Some(reset) =
                            self.mobility.update(v, replace || evidence_changed, locale)
                        else {
                            if replace {
                                self.retract_mobility(v);
                            }
                            continue;
                        };
                        reported_vehicle_subject = identified_subject(v);
                        let tracker_subject =
                            self.tracker.as_ref().and_then(|t| t.subject.as_deref());
                        if self.mobility.on_foot()
                            || (reset && !tracker_updated)
                            || different_subject(tracker_subject, reported_vehicle_subject)
                        {
                            self.clear_vehicle_tracker();
                        }
                        let text = self.mobility.label(locale);
                        if text.is_empty() {
                            self.clear_mobility();
                            continue;
                        }
                        self.mobility_text = Some(qualified(locale, &text, possible));
                        self.candidate_vehicle = possible;
                        self.mobility_age_sec = 0.0;
                        self.report_age_sec = 0.0;
                    }
                }
                "threat" => {
                    if op == "clear" {
                        self.threat_tags.clear();
                    } else if let Some(v) = vals {
                        self.update_threat(v, possible);
                    }
                }
                "suspects" => {
                    if op == "clear" {
                        self.suspects_count_label = None;
                        self.suspects_count_raw = None;
                    } else if let Some(v) = vals {
                        let raw = SuspectsCountRaw {
                            values: v.clone(),
                            primary: "label",
                            fallbacks: &["labelEn", "state"],
                            possible,
                        };
                        let rendered = raw.render(locale);
                        if !rendered.is_empty() {
                            self.report_age_sec = 0.0;
                            self.suspects_count_label = Some(rendered);
                            self.suspects_count_raw = Some(raw);
                            self.count_age_sec = 0.0;
                        }
                    }
                }
                "clothing" | "appearance" => {
                    let person = subject_id(&eff["values"]);
                    let subject = if person == "unattributed" {
                        sole_subject.as_deref().unwrap_or(person)
                    } else {
                        person
                    };
                    if subject != "inherit_composed_subject" && !historical {
                        self.update_person(
                            subject,
                            target,
                            &eff["values"],
                            op == "clear",
                            possible,
                        );
                    }
                }
                "deployment" => {
                    if op == "clear" && canonical_unit_key(&eff["values"]).is_empty() {
                        if eff["values"]["all"] == true {
                            self.deployments.clear();
                        }
                        continue;
                    }
                    if let Some(v) = vals {
                        let raw_unit = text_field(v, "unit");
                        let unit_key = canonical_unit_key(v);
                        let unit = localized_value(locale, v, "unit", &["unitEn", "unitKey"]);
                        let stage_raw = text_field(v, "stage");
                        if op != "clear"
                            && (historical
                                || matches!(
                                    text_field(v, "instanceScope"),
                                    "single_unspecified" | "multiple_subset"
                                )
                                || (qualifiers["time_scope"] == "future"
                                    && !matches!(
                                        stage_raw,
                                        "ordered" | "requested" | "expected" | "authorized"
                                    ))
                                || (matches!(stage_raw, "reported" | "")
                                    && text_field(v, "label").is_empty()))
                        {
                            continue;
                        }
                        if op == "clear" || matches!(stage_raw, "withdrawn" | "unavailable") {
                            self.deployments.retain(|d| d.unit_key != unit_key);
                            continue;
                        }
                        let stage = stage_raw.to_owned();
                        let direction = {
                            let d = localized_value(
                                locale,
                                v,
                                "direction",
                                &["directionEn", "directionKey"],
                            );
                            (!d.is_empty()).then_some(d)
                        };
                        let is_urgent = matches!(stage_raw, "arrived" | "on_scene" | "deployed")
                            || is_urgent_unit(raw_unit)
                            || is_urgent_unit(&unit_key)
                            || is_urgent_unit(&unit)
                            || is_urgent_unit(text_field(v, "unitEn"))
                            || is_urgent_unit(text_field(v, "unitKey"));
                        let mut detail = {
                            let lbl = localized_value(locale, v, "label", &["labelEn", "labelKey"]);
                            (!lbl.is_empty() && lbl != unit).then_some(lbl)
                        };
                        if possible && !matches!(stage_raw, "expected" | "requested") {
                            let fallback = deployment_label(locale, stage_raw);
                            detail = Some(qualified(
                                locale,
                                detail.as_deref().unwrap_or(fallback.as_ref()),
                                true,
                            ));
                        }
                        let used_assignment = direction.is_none();
                        self.record_deployment(
                            unit_key,
                            unit,
                            stage,
                            detail,
                            direction.or_else(|| assignment.clone()),
                            is_urgent,
                            Some(v.clone()),
                            possible,
                            used_assignment.then(|| assignment_raw.clone()).flatten(),
                        );
                    }
                }
                "majorEvent" => {
                    if op == "clear" {
                        self.clear_event();
                    } else if let Some(v) = vals {
                        let source = MajorEventSource::Structured {
                            values: v.clone(),
                            possible,
                            witness: qualifiers["evidence_source"] == "witness",
                            multiple_officers_down: report.and_then(VerifiedReport::rule)
                                == Some("dispatch: multiple officers down"),
                        };
                        let (title, detail) = source.render(locale);
                        self.show_event(&title, &detail, source);
                    }
                }
                _ => {}
            }
        }
    }

    fn retract(&mut self, values: &Value, scopes: &[Value], sole_subject: Option<&str>) {
        for name in scopes.iter().filter_map(Value::as_str) {
            match name {
                "threat" => self.threat_tags.clear(),
                "majorEvent" => self.clear_event(),
                "location" => self.clear_location(),
                "tracker" => self.tracker = None,
                "suspects" => {
                    self.suspects_count_label = None;
                    self.suspects_count_raw = None;
                }
                "mobility" => self.retract_mobility(values),
                "appearance" | "clothing" => {
                    let subject = values.get("subjectId").map(|_| subject_id(values));
                    for person in &mut self.suspects {
                        if subject.is_some_and(|s| s != person.subject) {
                            continue;
                        }
                        if name == "appearance" {
                            person.appearance.clear();
                            person.appearance_raw.clear();
                            person.card.appearance.clear();
                        } else {
                            person.card.clothing = ClothingSnapshot::default();
                            person.clothing_types.clear();
                            person.clothing_raw.clear();
                        }
                    }
                    self.suspects.retain(|s| !empty_suspect(&s.card));
                    if self.suspects.len() <= 1 {
                        self.multiple_people = false;
                    }
                }
                "deployment" => {
                    let key = canonical_unit_key(values);
                    if !key.is_empty() {
                        self.deployments.retain(|d| d.unit_key != key);
                    }
                }
                "visual"
                    if self.visual_state != PoliceVisualState::VisualConfirmed
                        || values["reference"].is_string() =>
                {
                    self.clear_visual()
                }
                "visual.candidate_match" | "suspected_visual" if self.candidate => {
                    self.clear_visual()
                }
                "vehicle" | "suspect_vehicle" if !self.mobility.on_foot() => {
                    self.retract_mobility(values);
                }
                "mobility.candidate_vehicle_match" if self.candidate_vehicle => {
                    self.retract_mobility(values)
                }
                "appearance.name" | "appearance.identityConfirmed" => {
                    let subject = if !text_field(values, "subjectId").is_empty() {
                        subject_id(values)
                    } else if self.multiple_people {
                        continue;
                    } else {
                        sole_subject.unwrap_or("unattributed")
                    };
                    if let Some(person) = self.suspects.iter_mut().find(|s| s.subject == subject) {
                        if person.appearance.remove("name").is_some() {
                            person.appearance_raw.remove("name");
                            person.sync_appearance();
                            self.suspects.retain(|s| !empty_suspect(&s.card));
                            if self.suspects.len() <= 1 {
                                self.multiple_people = false;
                            }
                        }
                    }
                }
                _ => {
                    if let Some(stage) = name.strip_prefix("deployment.") {
                        let unit_key = canonical_unit_key(values);
                        self.deployments.retain(|d| {
                            d.stage != stage || (!unit_key.is_empty() && unit_key != d.unit_key)
                        });
                    }
                }
            }
        }
    }

    fn sole_subject(&mut self, effects: &[Value]) -> Option<String> {
        if self.multiple_people {
            return None;
        }
        let existing_name = match self.suspects.as_slice() {
            [person] => person.appearance.get("name").map(String::as_str),
            _ => None,
        };
        let mut known = self
            .suspects
            .iter()
            .map(|s| s.subject.as_str())
            .find(|&id| id != "unattributed");
        for effect in effects {
            if effect["operation"] == "clear"
                || effect["op"] == "clear"
                || matches!(
                    effect["qualifiers"]["time_scope"].as_str(),
                    Some("future" | "historical")
                )
                || !suspect_fact(effect)
            {
                continue;
            }
            let values = &effect["values"];
            if effect["target"] == "suspects"
                && matches!(values["state"].as_str(), Some("multiple" | "split"))
            {
                self.multiple_people = true;
                return None;
            }
            if !matches!(effect["target"].as_str(), Some("appearance" | "clothing")) {
                continue;
            }
            if effect["target"] == "appearance"
                && effect["qualifiers"]["certainty"] != "possible"
                && values["identityConfirmed"] == true
            {
                let incoming_name = first_non_empty(values, &["name", "nameEn"]);
                if let Some(prior_name) = existing_name {
                    if !incoming_name.is_empty() && !prior_name.eq_ignore_ascii_case(incoming_name)
                    {
                        self.multiple_people = true;
                        return None;
                    }
                }
            }
            let id = subject_id(values);
            if matches!(id, "unattributed" | "inherit_composed_subject") {
                continue;
            }
            if id == "additional" || known.is_some_and(|prior| prior != id) {
                self.multiple_people = true;
                return None;
            }
            known = Some(id);
        }
        let id = known?.to_owned();
        if let [person] = self.suspects.as_mut_slice() {
            if person.subject == "unattributed" {
                person.subject.clone_from(&id);
            }
        }
        Some(id)
    }

    fn update_person(
        &mut self,
        subject: &str,
        target: &str,
        values: &Value,
        clear: bool,
        possible: bool,
    ) {
        let index = match self.suspects.iter().position(|s| s.subject == subject) {
            Some(i) => i,
            None if clear => return,
            None => {
                let i = self
                    .suspects
                    .partition_point(|s| s.subject.as_str() < subject);
                self.suspects.insert(
                    i,
                    Suspect {
                        subject: subject.to_owned(),
                        ..Default::default()
                    },
                );
                i
            }
        };
        let locale = self.locale;
        let person = &mut self.suspects[index];
        if target == "clothing" {
            person.update_clothing(values, clear, possible, locale);
        } else {
            person.update_appearance(values, clear, possible, locale);
        }
        if empty_suspect(&person.card) {
            self.suspects.remove(index);
            if self.suspects.len() <= 1 {
                self.multiple_people = false;
            }
        } else {
            if !clear && person.age_sec == 0.0 {
                self.report_age_sec = 0.0;
            }
            self.prune_suspects();
        }
    }

    pub fn snapshot(&self) -> PoliceHudState {
        let enabled = self.cfg.display != ChannelDisplayMode::Off;
        let wanted = enabled && self.wanted_level > 0;
        let major_visible = wanted
            && self.cfg.show_major_event_banner
            && self.major_event_remaining_sec > 0.0
            && (!self.major_event_title.is_empty() || !self.major_event_detail.is_empty());
        let caption_visible = enabled && self.cfg.show_caption && self.caption_remaining_sec > 0.0;
        let mut state =
            PoliceHudState {
                visible: major_visible || caption_visible,
                wanted_level: self.wanted_level,
                visual_state: self.visual_state,
                visual_headline: self.visual_headline.clone(),
                visual_age_sec: self.visual_age_sec,
                report_age_sec: self.report_age_sec,
                mobility_text: self.mobility_text.clone(),
                mobility_age_sec: self.mobility_age_sec,
                tracker_age_sec: self.tracker.as_ref().map_or(0.0, |t| t.age_sec),
                location_text: self.location_text.clone(),
                location_age_sec: self.location_age_sec,
                tracker_text: self.tracker.as_ref().map(|t| t.label.clone()),
                threat_tags: self
                    .threat_tags
                    .iter()
                    .filter(|tag| !tag.text.is_empty())
                    .map(|tag| tag.text.clone())
                    .collect(),
                suspects_count_label: self.suspects_count_label.clone(),
                suspects: self
                    .suspects
                    .iter()
                    .map(|s| s.snapshot(self.suspects.len() > 1, self.locale))
                    .collect(),
                deployments: self
                    .deployments
                    .iter()
                    .map(|d| DeploymentItem {
                        unit_label: d.unit_label.clone(),
                        stage_label: d.detail.as_deref().map(str::to_owned).unwrap_or_else(|| {
                            deployment_label(self.locale, &d.stage).into_owned()
                        }),
                        age_sec: d.age_sec,
                        direction: d.direction.clone(),
                        remaining_sec: d.remaining_sec,
                        is_urgent: d.is_urgent && d.remaining_sec > 0.0,
                    })
                    .collect(),
                major_event: MajorEventBanner {
                    visible: major_visible,
                    title: self.major_event_title.clone(),
                    detail: self.major_event_detail.clone(),
                    alpha: if major_visible { 1.0 } else { 0.0 },
                },
                caption_source: self.caption_source.clone(),
                caption_translated: self.caption_translated.clone(),
                caption_visible,
                card_alpha: 0.0,
                caption_alpha: if caption_visible { 1.0 } else { 0.0 },
            };
        if wanted && self.cfg.show_status_card && state.has_dispatch_facts() {
            state.card_alpha = 1.0;
            state.visible = true;
        }
        state
    }
}

fn is_urgent_unit(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    if text.contains("特警") || text.contains("直升机") || text.contains("直升機") {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    lower.contains("swat")
        || lower.contains("helicopter")
        || lower.contains("heli")
        || lower.contains("noose")
        || lower.contains("tactical")
}

fn assignment_location_raw(effects: &[Value]) -> Option<(Value, bool)> {
    let mut deployments = effects.iter().filter(|e| {
        e["target"] == "deployment"
            && operation(e) != "clear"
            && e["qualifiers"]["time_scope"] != "historical"
    });
    let deployment = deployments.next()?;
    let future = deployment["qualifiers"]["time_scope"] == "future";
    if deployments.next().is_some()
        || (future
            && !matches!(
                text_field(&deployment["values"], "stage"),
                "ordered" | "requested" | "expected" | "authorized"
            ))
    {
        return None;
    }
    let mut places = effects.iter().filter(|e| {
        e["target"] == "location"
            && operation(e) != "clear"
            && e["qualifiers"]["time_scope"] != "historical"
            && ((e["qualifiers"]["time_scope"] == "future") == future
                || (future
                    && e["qualifiers"]["time_scope"] == "current"
                    && matches!(
                        text_field(&e["values"], "role"),
                        "police_destination" | "unit_destination"
                    )))
            && LocationKind::of(&e["values"]) == LocationKind::Unit
    });
    let location = places.next()?;
    if places.next().is_some() {
        return None;
    }
    Some((
        location["values"].clone(),
        location["qualifiers"]["certainty"] == "possible",
    ))
}

fn format_assignment_place(locale: Locale, values: &Value, possible: bool) -> Option<String> {
    let place = place_text(locale, values);
    if place.is_empty() {
        return None;
    }
    let place = qualified(locale, &place, possible);
    Some(if values["role"] == "police_origin" {
        match locale {
            Locale::ZhHans => format!("从{place}出发"),
            Locale::ZhHant => format!("從{place}出發"),
            _ => format!("{} {place}", locale.text(Message::LocDeparted)),
        }
    } else {
        place
    })
}

impl Suspect {
    fn snapshot(&self, multiple: bool, locale: Locale) -> PoliceSuspectCard {
        let mut card = self.card.clone();
        if card.label.is_empty() {
            card.label = match self.subject.as_str() {
                id @ ("A" | "B" | "C") => format!("{} {id}", locale.text(Message::TagSuspect)),
                "additional" => locale.text(Message::SuspectAnother).into(),
                "unattributed" if multiple => locale.text(Message::SuspectUnidentified).into(),
                _ => locale.text(Message::TagSuspect).into(),
            };
        }
        card
    }

    fn sync_appearance(&mut self) {
        self.card.appearance = self
            .appearance
            .values()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" · ");
    }

    fn relocalize(&mut self, locale: Locale) {
        if !self.appearance_raw.is_empty() {
            self.appearance.clear();
            for (key, (raw, fallback, possible)) in &self.appearance_raw {
                let clean = if locale.is_chinese() || (!raw.is_empty() && !contains_cjk(raw)) {
                    raw.clone()
                } else if let Some(fb) = fallback.as_deref() {
                    humanize_key(fb)
                } else {
                    localize_free_text(locale, raw)
                };
                if !clean.is_empty() {
                    self.appearance
                        .insert(key.clone(), qualified(locale, &clean, *possible));
                }
            }
            self.sync_appearance();
        }
        if !self.clothing_raw.is_empty() {
            self.card.clothing = ClothingSnapshot::default();
            for (&part, (item, possible)) in &self.clothing_raw {
                update_clothing(&mut self.card.clothing, part, Some(item), *possible, locale);
            }
        }
    }

    fn update_appearance(&mut self, values: &Value, clear: bool, possible: bool, locale: Locale) {
        let mut update = |key: &str, value: &Value, fallback_key: Option<&str>| {
            if clear {
                self.appearance.remove(key);
                self.appearance_raw.remove(key);
            } else {
                let raw = value.as_str().map(str::trim).unwrap_or_default();
                let clean = if locale.is_chinese() || (!raw.is_empty() && !contains_cjk(raw)) {
                    raw.to_owned()
                } else if let Some(fb) = fallback_key {
                    humanize_key(fb)
                } else {
                    localize_free_text(locale, raw)
                };
                if !clean.is_empty() {
                    if possible && self.appearance.contains_key(key) {
                        return;
                    }
                    self.appearance
                        .insert(key.to_owned(), qualified(locale, &clean, possible));
                    self.appearance_raw.insert(
                        key.to_owned(),
                        (raw.to_owned(), fallback_key.map(str::to_owned), possible),
                    );
                    self.age_sec = 0.0;
                }
            }
        };
        if let Some(attrs) = values["attributes"].as_object() {
            for (key, value) in attrs {
                let fb = value["valueKey"]
                    .as_str()
                    .or_else(|| value["descriptionEn"].as_str());
                update(key, &value["description"], fb);
            }
        }
        if let Some(key) = values["attribute"].as_str() {
            let fb = values["descriptionEn"]
                .as_str()
                .or_else(|| values["valueKey"].as_str());
            update(key, &values["description"], fb);
        } else if values["description"].is_string() {
            let fb = values["descriptionEn"].as_str();
            update("description", &values["description"], fb);
        } else if values["marking"].is_string() {
            let fb = values["markingEn"].as_str();
            update("marking", &values["marking"], fb);
        }
        if !possible && values["identityConfirmed"] == true {
            update("name", &values["name"], values["nameEn"].as_str());
        }
        self.sync_appearance();
    }

    fn update_clothing(&mut self, values: &Value, clear: bool, possible: bool, locale: Locale) {
        let removed = values["removedItemKey"]
            .as_str()
            .or_else(|| values["removedItem"].as_str());
        let mut apply = |part: &str, item: &Value| {
            let name = match part {
                "top" => "top",
                "bottom" => "bottom",
                "fullBody" | "full_body" | "outfit" => "fullBody",
                "headwear" | "headgear" | "hat" | "mask" => "headgear",
                _ => return,
            };
            if clear {
                if removed.is_some_and(|key| {
                    !self
                        .clothing_types
                        .get(name)
                        .is_some_and(|old| old.eq_ignore_ascii_case(key))
                }) {
                    return;
                }
                self.clothing_types.remove(name);
                self.clothing_raw.remove(name);
                update_clothing(&mut self.card.clothing, name, None, false, locale);
            } else {
                let desc = clothing_desc(locale, item);
                if desc.is_empty() || (possible && self.clothing_types.contains_key(name)) {
                    return;
                }
                if name == "fullBody" && item["replacement"] == true && !possible {
                    for old in ["top", "bottom"] {
                        update_clothing(&mut self.card.clothing, old, None, false, locale);
                        self.clothing_types.remove(old);
                        self.clothing_raw.remove(old);
                    }
                } else if matches!(name, "top" | "bottom")
                    && !possible
                    && item["replacement"] == true
                {
                    update_clothing(&mut self.card.clothing, "fullBody", None, false, locale);
                    self.clothing_types.remove("fullBody");
                    self.clothing_raw.remove("fullBody");
                }
                let key = item["typeKey"]
                    .as_str()
                    .or_else(|| item["type"].as_str())
                    .unwrap_or(&desc);
                self.clothing_types.insert(name, key.to_owned());
                self.clothing_raw.insert(name, (item.clone(), possible));
                update_clothing(&mut self.card.clothing, name, Some(item), possible, locale);
                self.age_sec = 0.0;
            }
        };
        if let Some(items) = values["parts"].as_object() {
            for (part, item) in items {
                apply(part, item);
            }
        } else if clear {
            if let Some(names) = values["parts"].as_array() {
                for part in names.iter().filter_map(Value::as_str) {
                    apply(part, &Value::Null);
                }
            }
        }
    }
}

fn empty_suspect(card: &PoliceSuspectCard) -> bool {
    let clothing = &card.clothing;
    card.appearance.is_empty()
        && clothing.top.is_none()
        && clothing.bottom.is_none()
        && clothing.full_body.is_none()
        && clothing.headgear.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn phase_changes_without_new_intel_neither_show_nor_extend_the_panel() {
        let mut fsm = PoliceDispatchFsm::new(PoliceLayoutConfig {
            keep_intel_until_clear: false,
            status_idle_timeout_sec: 3.0,
            ..Default::default()
        });
        fsm.set_wanted_level(3);
        for phase in ["reported", "pursuit", "heat", "visual_lost"] {
            let report = json!({"effects":[{"target":"wantedPhase","values":{"state":phase}}]});
            fsm.apply_annotation(&report.to_string(), None, None, 0.0);
            assert!(!fsm.snapshot().visible, "{phase}");
        }
        fsm.apply_annotation(
            r#"{"suspects":[{}],"threat_tags":[" "],"deployments":[{}]}"#,
            None,
            None,
            0.0,
        );
        assert!(!fsm.snapshot().visible);
        fsm.apply_annotation(r#"{"location":"海湾"}"#, None, None, 0.0);
        fsm.tick(2.0);
        for report in [
            r#"{"effects":[{"target":"wantedPhase","values":{"state":"heat"}}]}"#,
            r#"{"effects":[]}"#,
            "{}",
            "invalid",
        ] {
            fsm.apply_annotation(report, None, None, 0.0);
        }
        fsm.tick(1.0);
        assert!(!fsm.snapshot().visible);
    }

    #[test]
    fn verified_incident_context_is_narrower_than_a_possible_sighting() {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(1);
        let report = json!({
            "metadata_status":"verified_event",
            "confirmed":{
                "events":[{"native_rule_name":"dispatch: receiving new reports - could be our suspect"}],
                "native_rule_hashes":["abcd"],
                "parameters":[{"slot_name":"a crime","value_basis":"verified_original_grammar_expansion","value_zh":"案件甲"}]
            },
            "ui_annotation":{
                "schema_version":1,"review_status":"accepted","ui_relevance":"update",
                "native_association_verified":true,"issues":[],"review_refs":["native:test:abcd:0"],
                "effects":[{"target":"visual","values":{"state":"suspected"},"qualifiers":{"certainty":"possible"}}]
            }
        });
        fsm.apply_annotation(&report.to_string(), None, None, 0.0);
        assert_eq!(fsm.snapshot().visual_headline, "疑似关联 · 案件甲");
        for (path, replacement) in [
            ("/confirmed/events/0/native_rule_name", json!("unrelated")),
            ("/confirmed/parameters/0/value_basis", json!("guessed")),
            ("/confirmed/parameters/0/slot_name", json!("area")),
            (
                "/ui_annotation/review_refs",
                json!(["native:test:abcd:0", "native:test:abcd:1"]),
            ),
            ("/ui_annotation/native_association_verified", json!(false)),
        ] {
            let mut other = report.clone();
            *other.pointer_mut(path).unwrap() = replacement;
            fsm.apply_annotation(&other.to_string(), None, None, 0.0);
            assert_eq!(fsm.snapshot().visual_headline, "疑似目击", "{path}");
        }
    }

    #[test]
    fn repeated_or_weaker_reports_do_not_duplicate_tags_or_restart_alerts() {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(2);
        fsm.apply_annotation(
            r#"{"effects":[
            {"target":"threat","values":{"label":"危险"}},
            {"target":"threat","values":{"label":"武装嫌犯"}}
        ]}"#,
            None,
            None,
            0.0,
        );
        let report = r#"{"effects":[
            {"target":"threat","values":{"label":"武装嫌犯","weaponClass":"类别甲"}},
            {"target":"majorEvent","values":{"kind":"officer_injured","label":"警员可能受伤"},
             "qualifiers":{"certainty":"possible","evidence_source":"witness"}}
        ]}"#;
        fsm.apply_annotation(report, None, None, 0.0);
        fsm.tick(4.0);
        fsm.apply_annotation(report, None, None, 0.0);
        fsm.apply_annotation(
            r#"{"effects":[
            {"target":"threat","values":{"label":"武装嫌犯"}},
            {"target":"threat","values":{"label":"可能携带武器","certainty":"suspected"}}
        ]}"#,
            None,
            None,
            0.0,
        );
        let state = fsm.snapshot();
        assert_eq!(state.threat_tags, ["危险", "类别甲"]);
        assert_eq!(state.major_event.title, "警员可能受伤");
        assert_eq!(state.major_event.detail, "报警人报告");
        fsm.tick(3.0);
        assert!(!fsm.snapshot().major_event.visible);
        fsm.apply_annotation(report, None, None, 0.0);
        assert!(fsm.snapshot().major_event.visible);
        fsm.apply_annotation(
            r#"{"effects":[
            {"target":"majorEvent","operation":"clear"},
            {"target":"threat","operation":"clear"}
        ]}"#,
            Some("Final"),
            None,
            2.0,
        );
        let state = fsm.snapshot();
        assert!(!state.major_event.visible && !state.has_dispatch_facts());
        assert!(state.caption_visible);
    }

    #[test]
    fn orders_and_possible_facts_are_distinct_from_confirmed_reports() {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(3);
        fsm.apply_annotation(r#"{"effects":[
            {"target":"deployment","values":{"unit":"增援","stage":"ordered"}},
            {"target":"location","values":{"role":"incident_site","place":"北桥"},"qualifiers":{"certainty":"possible"}},
            {"target":"majorEvent","values":{"kind":"officer_down"},"qualifiers":{"certainty":"possible"}},
            {"target":"visual","values":{"state":"confirmed"},"qualifiers":{"certainty":"possible"}}
        ]}"#,None,None,0.0);
        let s = fsm.snapshot();
        assert_eq!(s.deployments[0].stage_label, "已下令响应");
        assert_eq!(s.major_event.title, "疑似警员倒地");
        assert_eq!(s.location_text.as_deref(), Some("疑似案发地 北桥"));
        assert_eq!(s.visual_headline, "疑似目击");
        fsm.apply_annotation(
            r#"{"effects":[
            {"target":"deployment","values":{"unit":"增援","stage":"dispatched"}},
            {"target":"clear","operation":"clear","values":{"scope":"deployment.ordered"}}
        ]}"#,
            None,
            None,
            0.0,
        );
        let s = fsm.snapshot();
        assert_eq!(s.deployments.len(), 1);
        assert_eq!(s.deployments[0].stage_label, "已派遣");
        fsm.apply_annotation(
            r#"{"effects":[
            {"target":"clear","operation":"clear","values":{"scope":"all_police_hud"}},
            {"target":"deployment","values":{"unit":"增援","stage":"ordered"}}
        ]}"#,
            Some("Final"),
            None,
            2.0,
        );
        let s = fsm.snapshot();
        assert!(s.caption_visible && !s.has_dispatch_facts() && !s.major_event.visible);
        fsm.apply_annotation(r#"{"clear":true}"#, Some("End"), None, 2.0);
        assert_eq!(fsm.snapshot().caption_source, "End");
    }

    #[test]
    fn native_wanted_levels_do_not_keep_an_empty_board_on_screen() {
        let mut fsm = PoliceDispatchFsm::new(PoliceLayoutConfig {
            keep_intel_until_clear: false,
            fact_expire_sec: 5.0,
            status_idle_timeout_sec: 3.0,
            ..Default::default()
        });
        assert!(!fsm.snapshot().visible);
        for level in 1..=6 {
            fsm.set_wanted_level(level);
            let s = fsm.snapshot();
            assert!(!s.visible && s.card_alpha == 0.0);
            assert_eq!(s.wanted_level, level);
            assert_eq!(s.visual_state, PoliceVisualState::None);
            assert!(!s.caption_visible);
        }

        fsm.apply_annotation(
            r#"{"location":"Pier","visual":{"state":"lost"}}"#,
            None,
            None,
            0.0,
        );
        fsm.tick(2.0);
        fsm.apply_annotation(r#"{"mobility":"On foot"}"#, None, None, 0.0);
        fsm.tick(2.0);
        fsm.apply_annotation(r#"{"deployments":[{"unit_label":"Air"}]}"#, None, None, 0.0);
        fsm.tick(1.0);
        let s = fsm.snapshot();
        assert!(s.location_text.is_none());
        assert_eq!(s.visual_state, PoliceVisualState::None);
        assert_eq!(s.visual_age_sec, 0.0);
        assert!(s.mobility_text.is_some());
        assert!(s.visible && s.card_alpha > 0.0);
        fsm.tick(2.0);
        let s = fsm.snapshot();
        assert!(!s.visible && s.card_alpha == 0.0);
        assert!(s.mobility_text.is_none() && s.deployments.is_empty());
        fsm.apply_annotation("{}", Some("Update"), None, 2.0);
        assert!(fsm.snapshot().deployments.is_empty());
    }

    #[test]
    fn card_banner_and_single_language_captions_respect_config_and_zero_stars() {
        let mut cfg = PoliceLayoutConfig {
            show_status_card: false,
            show_major_event_banner: false,
            ..Default::default()
        };
        let mut fsm = PoliceDispatchFsm::new(cfg.clone());
        fsm.set_wanted_level(2);
        fsm.apply_annotation(r#"{"major_event":{"title":"Update"}}"#, None, None, 0.0);
        assert!(!fsm.snapshot().visible);
        fsm.apply_annotation("{}", None, Some("收到"), 2.0);
        let s = fsm.snapshot();
        assert!(s.visible && s.caption_visible && !s.major_event.visible);
        assert_eq!(s.card_alpha, 0.0);
        assert_eq!(s.caption_translated, "收到");
        fsm.apply_annotation("invalid", Some("Clear"), None, 2.0);
        let s = fsm.snapshot();
        assert_eq!(s.caption_source, "Clear");
        assert!(s.caption_translated.is_empty());
        cfg.display = ChannelDisplayMode::Off;
        fsm.set_config(cfg);
        let s = fsm.snapshot();
        assert!(!s.visible && !s.caption_visible);
        fsm.set_wanted_level(0);
        fsm.set_config(PoliceLayoutConfig::default());
        assert!(!fsm.snapshot().visible);
        fsm.set_wanted_level(1);
        let s = fsm.snapshot();
        assert!(s.location_text.is_none() && !s.caption_visible && !s.major_event.visible);
    }

    #[test]
    fn zero_stars_clear_pursuit_once_and_allow_new_captions_only() {
        let mut fsm = PoliceDispatchFsm::new(PoliceLayoutConfig {
            caption_trigger: PoliceCaptionTrigger::Always,
            ..Default::default()
        });
        let report = r#"{"location":"Pier","major_event":{"title":"Report"}}"#;
        fsm.set_wanted_level(2);
        fsm.apply_annotation(report, Some("Old report"), None, 4.0);
        let s = fsm.snapshot();
        assert!(s.caption_visible && s.major_event.visible && s.location_text.is_some());
        fsm.set_wanted_level(0);
        let s = fsm.snapshot();
        assert!(!s.visible && s.caption_source.is_empty() && s.location_text.is_none());

        fsm.apply_annotation(report, Some("New report"), None, 3.0);
        fsm.set_wanted_level(0);
        fsm.tick(1.0);
        let s = fsm.snapshot();
        assert!(s.visible && s.caption_visible);
        assert_eq!(s.caption_source, "New report");
        assert_eq!(s.card_alpha, 0.0);
        assert!(s.location_text.is_none() && !s.major_event.visible);
        fsm.set_config(PoliceLayoutConfig {
            display: ChannelDisplayMode::Off,
            ..Default::default()
        });
        assert!(!fsm.snapshot().visible);
        fsm.set_config(PoliceLayoutConfig::default());
        fsm.set_wanted_level(0);
        fsm.tick(2.0);
        assert!(!fsm.snapshot().visible);
        fsm.set_wanted_level(1);
        let s = fsm.snapshot();
        assert!(!s.visible && !s.caption_visible && !s.major_event.visible);
        assert!(s.location_text.is_none());
    }

    #[test]
    fn structured_dispatch_updates_visual_route_and_vehicle() {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(2);
        fsm.apply_annotation(
            r#"{"ui_annotation":{"effects":[
                {"target":"visual","operation":"set","values":{"state":"visual"}},
                {"target":"location","operation":"set","values":{"direction":"向东","role":"route"}},
                {"target":"mobility","operation":"set","values":{"mode":"car","colorKey":"pink","vehicleClass":"厢型车"}},
                {"target":"deployment","operation":"set","values":{"unit":"6-3-2","stage":"dispatched"}}
            ]}}"#,
            None, None, 0.0,
        );
        let s = fsm.snapshot();
        assert_eq!(s.visual_state, PoliceVisualState::VisualConfirmed);
        assert_eq!(s.location_text.as_deref(), Some("向东"));
        assert_eq!(s.mobility_text.as_deref(), Some("驾车 · 粉色 · 厢型车"));
        assert_eq!(s.deployments[0].stage_label, "已派遣");
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"visual","values":{"state":"lost"}},
                {"target":"mobility","operation":"replace","values":{"mode":"unknown","model":"轿车"}},
                {"target":"deployment","values":{"unit":"6-3-2","stage":"withdrawn"}}
            ]}"#,
            None, None, 0.0,
        );
        let s = fsm.snapshot();
        assert_eq!(s.visual_state, PoliceVisualState::VisualLost);
        assert_eq!(s.mobility_text.as_deref(), Some("轿车"));
        assert!(s.deployments.is_empty());
        fsm.apply_annotation(
            r#"{"effects":[{"target":"visual","values":{"state":"regained"}}]}"#,
            None,
            None,
            0.0,
        );
        assert_eq!(
            fsm.snapshot().visual_state,
            PoliceVisualState::VisualConfirmed
        );
    }

    #[test]
    fn only_a_verified_single_branch_can_supply_contextual_vehicle_facts() {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(2);
        let report = serde_json::json!({
            "metadata_status": "verified_event",
            "confirmed": {"native_rule_hashes":["83cb0576"],"events":[{"event_id":390}]},
            "ui_annotation": {
                "schema_version":1, "review_status":"accepted", "ui_relevance":"update",
                "review_refs":["native:data.rpf@1ad43000:83cb0576:3"], "issues":[],
                "application_scope":"composed_only", "native_association_verified":true,
                "effects":[], "contextual_effects":[
                    {"target":"mobility","operation":"replace","values":{"mode":"vehicle","colorKey":"red"}},
                    {"target":"mobility","operation":"set","values":{"vehicleClass":"肌肉车","mode":"car"}}
                ]
            }
        });
        for (path, value) in [
            ("/metadata_status", serde_json::json!("source_candidate")),
            (
                "/ui_annotation/review_refs",
                serde_json::json!(["native:data:other:3"]),
            ),
            (
                "/ui_annotation/review_refs",
                serde_json::json!(["native:data:83cb0576:3", "native:data:83cb0576:2"]),
            ),
            (
                "/ui_annotation/contextual_effects/1/values/vehicleClass",
                serde_json::json!({"slot":"class"}),
            ),
            ("/ui_annotation/issues", serde_json::json!(["unresolved"])),
        ] {
            let mut other = report.clone();
            *other.pointer_mut(path).unwrap() = value;
            fsm.apply_annotation(&other.to_string(), Some("Caption"), None, 1.0);
            assert!(fsm.snapshot().caption_visible);
            assert!(fsm.snapshot().mobility_text.is_none(), "{path}");
        }
        fsm.apply_annotation(&report.to_string(), None, None, 0.0);
        assert_eq!(
            fsm.snapshot().mobility_text.as_deref(),
            Some("驾车 · 红色 · 肌肉车")
        );
    }

    #[test]
    fn people_keep_separate_descriptions_clothing_and_expiry() {
        let mut fsm = PoliceDispatchFsm::new(PoliceLayoutConfig {
            keep_intel_until_clear: false,
            fact_expire_sec: 5.0,
            ..Default::default()
        });
        fsm.set_wanted_level(2);
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"appearance","values":{"subjectId":"suspect_b","attributes":{"build":{"description":"瘦小"}}}},
                {"target":"appearance","values":{"subjectId":"suspect_a","attributes":{"age":{"description":"40多岁"}}}},
                {"target":"appearance","values":{"subjectId":"suspect_3","description":"50多岁"}},
                {"target":"clothing","values":{"subjectId":"A","parts":{"top":{"description":"蓝上衣"}}}},
                {"target":"clothing","values":{"subjectId":"suspect_b","parts":{"top":{"description":"黑上衣"}}}},
                {"target":"suspects","values":{"label":"多名嫌犯","state":"multiple"}}
            ]}"#,
            None, None, 0.0,
        );
        let people = fsm.snapshot().suspects;
        assert_eq!(people.len(), 3);
        assert_eq!(people[0].label, "嫌疑人 A");
        assert_eq!(people[0].appearance, "40多岁");
        assert_eq!(people[0].clothing.top.as_deref(), Some("蓝上衣"));
        assert_eq!(people[1].label, "嫌疑人 B");
        assert_eq!(people[1].appearance, "瘦小");
        assert_eq!(people[1].clothing.top.as_deref(), Some("黑上衣"));
        assert_eq!(people[2].label, "嫌疑人 C");
        assert_eq!(people[2].appearance, "50多岁");
        fsm.tick(3.0);
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"clothing","operation":"clear","values":{"subjectId":"suspect_1","parts":["top"]}},
                {"target":"appearance","values":{"subjectId":"B","attribute":"eyewear","description":"墨镜"}},
                {"target":"clothing","values":{"subjectId":"unassigned","parts":{"headgear":{"description":"帽子"}}}}
            ]}"#,
            None, None, 0.0,
        );
        let people = fsm.snapshot().suspects;
        assert_eq!(people.len(), 4);
        assert!(people[0].clothing.top.is_none());
        assert_eq!(people[1].clothing.top.as_deref(), Some("黑上衣"));
        assert!(people[1].appearance.contains("墨镜"));
        assert_eq!(people[3].label, "身份未明");
        fsm.tick(2.1);
        let s = fsm.snapshot();
        assert!(s.suspects_count_label.is_none());
        assert_eq!(s.suspects.len(), 2);
        assert_eq!(s.suspects[0].label, "嫌疑人 B");
        assert_eq!(s.suspects[1].clothing.headgear.as_deref(), Some("帽子"));
    }

    #[test]
    fn a_retracted_hat_does_not_erase_a_different_hat() {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(1);
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"clothing","values":{"subjectId":"unattributed","parts":{"headgear":{"typeKey":"cap","description":"白帽"}}}},
                {"target":"clothing","operation":"clear","values":{"parts":["headgear"],"removedItemKey":"helmet"}}
            ]}"#,
            None, None, 0.0,
        );
        assert_eq!(fsm.snapshot().suspects.len(), 1);
        fsm.apply_annotation(
            r#"{"effects":[{"target":"clothing","operation":"clear","values":{"parts":["headgear"],"removedItemKey":"cap"}}]}"#,
            None, None, 0.0,
        );
        assert!(fsm.snapshot().suspects.is_empty());
    }

    #[test]
    fn candidate_retractions_do_not_undo_confirmed_reports() {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(2);
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"visual","values":{"state":"visual"}},
                {"target":"mobility","values":{"mode":"foot"}},
                {"target":"visual","values":{"state":"suspected"}},
                {"target":"clear","operation":"clear","values":{"scope":["visual.candidate_match","mobility.candidate_vehicle_match"]}}
            ]}"#,
            None, None, 0.0,
        );
        let s = fsm.snapshot();
        assert_eq!(s.visual_state, PoliceVisualState::VisualConfirmed);
        assert_eq!(s.mobility_text.as_deref(), Some("徒步"));
    }

    #[test]
    fn a_unit_destination_does_not_replace_a_sighting_or_turn_a_breached_roadblock_into_a_request()
    {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(4);
        fsm.apply_annotation(r#"{"effects":[
            {"target":"location","values":{"role":"passed_landmark","place":"海湾码头"}},
            {"target":"deployment","values":{"unit":"路障","stage":"reported","label":"路障已被突破"}}
        ]}"#,None,None,0.0);
        fsm.tick(2.0);
        fsm.apply_annotation(
            r#"{"effects":[
            {"target":"location","values":{"role":"police_destination","place":"北桥"}},
            {"target":"deployment","values":{"unit":"巡逻车","stage":"ordered"}}
        ]}"#,
            None,
            None,
            0.0,
        );
        let s = fsm.snapshot();
        assert_eq!(s.location_text.as_deref(), Some("途经 海湾码头"));
        assert_eq!(s.location_age_sec, 2.0);
        assert_eq!(s.deployments[0].stage_label, "路障已被突破");
        assert_eq!(s.deployments[0].age_sec, 2.0);
        assert_eq!(s.deployments[1].age_sec, 0.0);
        assert_eq!(s.deployments[1].direction.as_deref(), Some("北桥"));
        fsm.apply_annotation(
            r#"{"effects":[{"target":"deployment","values":{"unit":"路障","stage":"deploying"}}]}"#,
            None,
            None,
            0.0,
        );
        assert_eq!(fsm.snapshot().deployments[0].stage_label, "部署中");
    }

    #[test]
    fn localizes_location_roles_and_ignores_stale_sightings() {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(3);
        fsm.apply_annotation(
            r#"{"effects":[
            {"target":"location","values":{"role":"last_seen","place":"河畔","direction":"west"}}
        ]}"#,
            None,
            None,
            0.0,
        );
        assert_eq!(
            fsm.snapshot().location_text.as_deref(),
            Some("最后目击 河畔 · 向西")
        );
        fsm.apply_annotation(r#"{"effects":[
            {"target":"location","values":{"role":"reported","place":"北岸"},"qualifiers":{"time_scope":"historical"}}
        ]}"#,None,None,0.0);
        assert_eq!(
            fsm.snapshot().location_text.as_deref(),
            Some("最后目击 河畔 · 向西")
        );
    }

    #[test]
    fn live_dispatch_stages_have_localized_labels() {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(3);
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"wantedPhase","values":{"state":"pursuit"}},
                {"target":"mobility","values":{"mode":"swimming"}},
                {"target":"deployment","values":{"unit":"增援","stage":"arriving"}},
                {"target":"deployment","values":{"unit":"空中单位","stage":"returning"}},
                {"target":"deployment","values":{"unit":"警力","stage":"authorized"}}
            ]}"#,
            None,
            None,
            0.0,
        );
        let s = fsm.snapshot();
        assert!(s.visual_headline.is_empty());
        assert_eq!(s.mobility_text.as_deref(), Some("游泳"));
        assert_eq!(s.deployments[0].stage_label, "即将抵达");
        assert_eq!(s.deployments[1].stage_label, "返回中");
        assert_eq!(s.deployments[2].stage_label, "已批准");
    }

    #[test]
    fn dispatch_retractions_preserve_unrelated_facts_and_the_final_caption() {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(2);
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"visual","values":{"state":"suspected"}},
                {"target":"location","values":{"place":"码头"}},
                {"target":"mobility","values":{"mode":"car"}},
                {"target":"threat","values":{"label":"危险"}},
                {"target":"appearance","values":{"attribute":"eyewear","description":"墨镜"}},
                {"target":"clothing","values":{"parts":{"top":{"description":"蓝上衣"}}}},
                {"target":"deployment","values":{"unit":"增援","stage":"ordered"}},
                {"target":"deployment","values":{"unit":"1","stage":"on_scene"}},
                {"target":"majorEvent","values":{"label":"通报"}},
                {"target":"tracker","values":{"label":"收到信号","active":true}}
            ]}"#,
            None,
            None,
            0.0,
        );
        let s = fsm.snapshot();
        assert_eq!(s.tracker_text.as_deref(), Some("收到信号"));
        assert_eq!(s.suspects[0].appearance, "墨镜");
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"appearance","operation":"clear","values":{"attribute":"eyewear","description":"墨镜"}},
                {"target":"clear","operation":"clear","values":{"scope":["threat","suspect_vehicle","visual.candidate_match"]}},
                {"target":"clear","operation":"clear","values":{"scope":["deployment.requested","deployment.ordered"],"unit":"增援"}},
                {"target":"tracker","values":{"label":"信号中断","active":false}}
            ]}"#,
            None, None, 0.0,
        );
        let s = fsm.snapshot();
        assert_eq!(s.visual_state, PoliceVisualState::None);
        assert_eq!(s.location_text.as_deref(), Some("码头"));
        assert_eq!(s.tracker_text.as_deref(), Some("信号中断"));
        assert!(s.threat_tags.is_empty() && s.mobility_text.is_none());
        assert!(s.suspects[0].appearance.is_empty());
        assert_eq!(s.suspects[0].clothing.top.as_deref(), Some("蓝上衣"));
        assert_eq!(s.deployments.len(), 1);
        assert_eq!(s.deployments[0].unit_label, "1");
        assert!(s.major_event.visible);
        fsm.apply_annotation(
            r#"{"effects":[{"target":"clear","operation":"clear","values":{"scope":"all_police_hud"}}]}"#,
            Some("Clear"), None, 2.0,
        );
        let s = fsm.snapshot();
        assert!(s.visible && s.card_alpha == 0.0 && s.caption_visible);
        assert!(s.location_text.is_none() && s.tracker_text.is_none() && !s.major_event.visible);
        assert!(s.suspects.is_empty() && s.deployments.is_empty());
    }

    #[test]
    fn structured_clothing_clear_removes_only_named_parts_and_their_swatches() {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(1);
        fsm.apply_annotation(
            r#"{"effects":[{"target":"clothing","operation":"set","values":{"parts":{
                "top":{"description":"T-shirt","colorKey":"bright green"},
                "bottom":{"description":"Jeans","colorKey":"blue"},
                "headgear":{"description":"Hat"}
            }}}]}"#,
            None,
            None,
            0.0,
        );
        let swatch = fsm.snapshot().suspects[0].clothing.top_color_hex;
        assert!(swatch.is_some() && swatch != color_key_to_hex("green"));
        fsm.apply_annotation(
            r#"{"effects":[{"target":"clothing","operation":"clear","values":{"parts":["headgear","top"]}}]}"#,
            None, None, 0.0,
        );
        let c = &fsm.snapshot().suspects[0].clothing;
        assert!(c.top.is_none() && c.top_color_hex.is_none() && c.headgear.is_none());
        assert_eq!(c.bottom.as_deref(), Some("Jeans"));
        assert_eq!(c.bottom_color_hex, Some(0x3B6EA5));
        fsm.apply_annotation(
            r#"{"effects":[{"target":"clothing","op":"clear","values":{"parts":["bottom"]}}]}"#,
            None,
            None,
            0.0,
        );
        assert!(fsm.snapshot().suspects.is_empty());
    }

    #[test]
    fn fsm_transitions_timeouts_and_wanted_zero_clear() {
        let mut fsm = PoliceDispatchFsm::new(PoliceLayoutConfig {
            keep_intel_until_clear: false,
            ..Default::default()
        });
        fsm.set_wanted_level(3);

        let ann = r#"{
            "visual": {"state": "confirmed", "headline": "目击确认"},
            "mobility": "驾驶黑色跑车",
            "location": "Vice Beach",
            "threat_tags": ["持械"],
            "suspects_count_label": "2 名嫌疑人",
            "suspects": [{"label": "主犯", "appearance": "高个", "clothing": {"top": "夹克", "top_color_hex": 16711680}}],
            "deployments": [{"unit_label": "K9", "stage_label": "合围中", "direction": "东北", "is_urgent": true}],
            "major_event": {"title": "重型增援", "detail": "特警直升机已起飞"}
        }"#;

        fsm.apply_annotation(ann, Some("Suspect spotted!"), Some("发现嫌疑人！"), 4.0);
        let s = fsm.snapshot();
        assert!(s.visible);
        assert_eq!(s.visual_state, PoliceVisualState::VisualConfirmed);
        assert_eq!(s.suspects[0].clothing.top_color_hex, Some(0xFF0000));
        assert!(s.major_event.visible);
        assert!(s.caption_visible);

        fsm.tick(10.0);
        assert!(!fsm.snapshot().major_event.visible); // > 6.5s
        assert!(!fsm.snapshot().caption_visible); // > 4.0s
        fsm.apply_annotation(
            r#"{"deployments":[{"unit_label":"K9","stage_label":"已抵达","is_urgent":true}]}"#,
            None,
            None,
            0.0,
        );
        assert!((fsm.snapshot().deployments[0].remaining_sec - 20.0).abs() < 0.01);

        fsm.tick(31.0);
        assert_eq!(fsm.snapshot().card_alpha, 0.0);
        assert!(fsm.snapshot().suspects.is_empty());

        // Wanted level 0 clears immediately
        fsm.apply_annotation(r#"{"location":"Downtown"}"#, None, None, 0.0);
        assert!(fsm.snapshot().visible);
        fsm.set_wanted_level(0);
        assert!(!fsm.snapshot().visible);
        assert_eq!(fsm.snapshot().location_text, None);
    }

    #[test]
    fn non_zh_deployment_retract_distinct_patrol_units_and_folded_color_conflict() {
        for locale in [Locale::En, Locale::Ru, Locale::Ko, Locale::De] {
            let mut fsm = PoliceDispatchFsm::with_locale(PoliceLayoutConfig::default(), locale);
            fsm.set_wanted_level(3);

            fsm.apply_annotation(
                r#"{"effects":[
                    {"target":"deployment","op":"add","values":{"unit":"巡逻车","stage":"dispatched"}},
                    {"target":"deployment","op":"add","values":{"unit":"增援","stage":"en_route"}},
                    {"target":"deployment","op":"add","values":{"unit":"直升机","stage":"en_route"}}
                ]}"#,
                None,
                None,
                0.0,
            );
            assert_eq!(
                fsm.snapshot().deployments.len(),
                3,
                "locale={locale:?} should keep 巡逻车 and 增援 distinct"
            );

            fsm.apply_annotation(
                r#"{"effects":[
                    {"target":"clear","op":"clear","values":{"scope":"deployment","unit":"直升机"}}
                ]}"#,
                None,
                None,
                0.0,
            );
            assert_eq!(
                fsm.snapshot().deployments.len(),
                2,
                "locale={locale:?} retract(直升机) must remove deployment"
            );

            fsm.apply_annotation(
                r#"{"effects":[
                    {"target":"deployment","op":"clear","values":{"unit":"巡逻车"}}
                ]}"#,
                None,
                None,
                0.0,
            );
            assert_eq!(
                fsm.snapshot().deployments.len(),
                1,
                "locale={locale:?} clear(巡逻车) must only remove 巡逻车"
            );

            fsm.apply_annotation(
                r#"{"effects":[
                    {"target":"mobility","op":"set","values":{"mode":"vehicle","colorKey":"red","model":"Banshee","vehicleClass":"sports"}},
                    {"target":"tracker","op":"set","values":{"state":"active","trackedObject":"vehicle"}}
                ]}"#,
                None,
                None,
                0.0,
            );
            let before = fsm.snapshot();
            assert!(before
                .mobility_text
                .as_deref()
                .is_some_and(|s| s.contains("Banshee")));
            assert!(before.tracker_text.is_some());

            fsm.apply_annotation(
                r#"{"effects":[
                    {"target":"mobility","op":"set","values":{"mode":"vehicle","colorKey":"dark red"}}
                ]}"#,
                None,
                None,
                0.0,
            );
            let after = fsm.snapshot();
            assert!(
                after
                    .mobility_text
                    .as_deref()
                    .is_some_and(|s| !s.contains("Banshee")),
                "locale={locale:?} red -> dark red must reset prior model"
            );
            assert!(
                after.tracker_text.is_none(),
                "locale={locale:?} red -> dark red must clear prior vehicle tracker"
            );
        }
    }

    #[test]
    fn deployment_stage_retraction_works_in_all_non_chinese_locales() {
        for &locale in &Locale::ALL {
            if locale.is_chinese() {
                continue;
            }
            let mut fsm = PoliceDispatchFsm::with_locale(PoliceLayoutConfig::default(), locale);
            fsm.set_wanted_level(3);
            fsm.apply_annotation(
                r#"{"effects":[
                    {"target":"deployment","values":{"unit":"增援","stage":"ordered"}},
                    {"target":"deployment","values":{"unit":"直升机","stage":"en_route"}}
                ]}"#,
                None,
                None,
                0.0,
            );
            assert_eq!(fsm.snapshot().deployments.len(), 2, "{locale:?}");
            fsm.apply_annotation(
                r#"{"effects":[
                    {"target":"clear","operation":"clear","values":{"scope":"deployment.ordered","unit":"增援"}}
                ]}"#,
                None,
                None,
                0.0,
            );
            let deps = fsm.snapshot().deployments;
            assert_eq!(deps.len(), 1, "{locale:?} failed to retract ordered backup");
            assert_eq!(deps[0].unit_label, locale.text(Message::UnitHeli));
        }
    }

    #[test]
    fn keep_intel_caps_deployments_threats_and_suspects() {
        let mut fsm = PoliceDispatchFsm::new(PoliceLayoutConfig {
            keep_intel_until_clear: true,
            ..Default::default()
        });
        fsm.set_wanted_level(4);

        fsm.apply_annotation(
            r#"{"effects":[{"target":"deployment","values":{"unit":"SWAT-1","stage":"en_route"}}]}"#,
            None,
            None,
            0.0,
        );
        for i in 0..12 {
            fsm.tick(1.0);
            let msg = json!({
                "effects": [
                    {"target": "deployment", "values": {"unit": format!("Unit-{i}"), "stage": "dispatched"}},
                    {"target": "threat", "values": {"label": format!("Threat-{i}")}},
                    {"target": "appearance", "values": {"subjectId": format!("sub_{i:02}"), "description": format!("Desc-{i}")}}
                ]
            });
            fsm.apply_annotation(&msg.to_string(), None, None, 0.0);
        }
        let s = fsm.snapshot();
        assert_eq!(s.deployments.len(), MAX_DEPLOYMENTS);
        assert!(
            s.deployments.iter().any(|d| d.unit_label == "SWAT-1"),
            "urgent SWAT deployment should be prioritized"
        );
        assert_eq!(s.threat_tags.len(), MAX_THREAT_TAGS);
        assert!(s.threat_tags.iter().any(|t| t == "Threat-11"));
        assert!(!s.threat_tags.iter().any(|t| t == "Threat-0"));
        assert_eq!(s.suspects.len(), MAX_SUSPECTS);
        assert!(s.suspects.iter().any(|p| p.appearance == "Desc-11"));
        assert!(!s.suspects.iter().any(|p| p.appearance == "Desc-0"));
    }

    #[test]
    fn multiple_people_resets_when_retracted_and_sole_subject_protects_distinct_name() {
        let mut fsm = PoliceDispatchFsm::default();
        fsm.set_wanted_level(2);
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"appearance","values":{"subjectId":"suspect_a","name":"Alice","identityConfirmed":true}},
                {"target":"appearance","values":{"subjectId":"suspect_b","name":"Bob","identityConfirmed":true}}
            ]}"#,
            None,
            None,
            0.0,
        );
        assert!(fsm.multiple_people);
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"clear","operation":"clear","values":{"subjectId":"suspect_b","scope":"appearance"}}
            ]}"#,
            None,
            None,
            0.0,
        );
        assert_eq!(fsm.snapshot().suspects.len(), 1);
        assert!(
            !fsm.multiple_people,
            "multiple_people should reset once <= 1 suspect remains"
        );

        // Now sole suspect is Alice; an unattributed report with a different confirmed name must NOT overwrite Alice.
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"appearance","values":{"subjectId":"unattributed","name":"Charlie","identityConfirmed":true}}
            ]}"#,
            None,
            None,
            0.0,
        );
        let people = fsm.snapshot().suspects;
        assert_eq!(people.len(), 2);
        assert!(people.iter().any(|p| p.appearance == "Alice"));
        assert!(people.iter().any(|p| p.appearance == "Charlie"));
    }

    #[test]
    fn set_locale_rerenders_cached_state_immediately() {
        let mut fsm = PoliceDispatchFsm::with_locale(PoliceLayoutConfig::default(), Locale::ZhHans);
        fsm.set_wanted_level(3);
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"visual","values":{"state":"confirmed"}},
                {"target":"location","values":{"role":"last_seen","place":"北桥","placeEn":"North Bridge","direction":"west"}},
                {"target":"mobility","values":{"mode":"car","colorKey":"red","vehicleClass":"肌肉车","vehicleClassKey":"muscle_car"}},
                {"target":"deployment","values":{"unit":"增援","stage":"en_route"}},
                {"target":"clothing","values":{"subjectId":"suspect_a","parts":{"top":{"description":"红夹克","colorKey":"red","typeKey":"jacket"}}}}
            ]}"#,
            None,
            None,
            0.0,
        );
        assert_eq!(fsm.snapshot().visual_headline, "确认目击");
        fsm.set_locale(Locale::En);
        let en = fsm.snapshot();
        assert_eq!(en.visual_headline, "Visual confirmed");
        assert_eq!(
            en.mobility_text.as_deref(),
            Some("Driving · Red · Muscle Car")
        );
        assert_eq!(
            en.location_text.as_deref(),
            Some("Last seen North Bridge · Westbound")
        );
        assert_eq!(en.deployments[0].unit_label, "Backup");
        assert_eq!(en.deployments[0].stage_label, "En route");
        assert_eq!(en.suspects[0].clothing.top.as_deref(), Some("Red jacket"));
    }

    #[test]
    fn set_locale_rerenders_threat_tags_suspects_count_and_major_event() {
        let mut fsm = PoliceDispatchFsm::with_locale(PoliceLayoutConfig::default(), Locale::ZhHans);
        fsm.set_wanted_level(4);
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"visual","values":{"state":"confirmed"}},
                {"target":"threat","values":{"label":"武装嫌犯","weaponClass":"步枪","weaponClassEn":"Rifle"},"qualifiers":{"certainty":"possible"}},
                {"target":"threat","values":{"label":"危险"}},
                {"target":"suspects","values":{"label":"多名嫌犯","labelEn":"Multiple suspects","state":"multiple"}},
                {"target":"majorEvent","values":{"kind":"officer_down","detail":"海湾大道","detailEn":"Bay Blvd"},"qualifiers":{"certainty":"possible","evidence_source":"witness"}}
            ]}"#,
            None,
            None,
            0.0,
        );
        let zh = fsm.snapshot();
        assert_eq!(zh.threat_tags, vec!["疑似步枪", "危险"]);
        assert_eq!(zh.suspects_count_label.as_deref(), Some("多名嫌犯"));
        assert_eq!(zh.major_event.title, "疑似警员倒地");
        assert_eq!(zh.major_event.detail, "报警人报告 · 海湾大道");

        fsm.set_locale(Locale::En);
        let en = fsm.snapshot();
        assert_eq!(en.visual_headline, "Visual confirmed");
        assert_eq!(en.threat_tags, vec!["Possible Rifle", "Dangerous"]);
        assert_eq!(
            en.suspects_count_label.as_deref(),
            Some("Multiple suspects")
        );
        assert_eq!(en.major_event.title, "Possible Officer down");
        assert_eq!(en.major_event.detail, "Witness report · Bay Blvd");

        fsm.set_locale(Locale::Ja);
        let ja = fsm.snapshot();
        assert_eq!(
            ja.visual_headline,
            Locale::Ja.text(Message::PoliceSightConfirmed)
        );
        assert_eq!(
            ja.threat_tags,
            vec![
                qualified(Locale::Ja, "Rifle", true),
                Locale::Ja.text(Message::TagDangerous).to_owned()
            ]
        );
        assert_eq!(
            ja.suspects_count_label.as_deref(),
            Some("Multiple suspects")
        );
        assert_eq!(
            ja.major_event.title,
            qualified(Locale::Ja, Locale::Ja.text(Message::EventOfficerDown), true)
        );
        assert_eq!(
            ja.major_event.detail,
            format!(
                "{} · Bay Blvd",
                Locale::Ja.text(Message::EventWitnessReport)
            )
        );

        fsm.set_locale(Locale::ZhHans);
        let back = fsm.snapshot();
        assert_eq!(back.threat_tags, zh.threat_tags);
        assert_eq!(back.suspects_count_label, zh.suspects_count_label);
        assert_eq!(back.major_event.title, zh.major_event.title);
        assert_eq!(back.major_event.detail, zh.major_event.detail);
    }

    #[test]
    fn set_locale_rerenders_legacy_threat_tags_count_and_major_event() {
        let mut fsm = PoliceDispatchFsm::with_locale(PoliceLayoutConfig::default(), Locale::ZhHans);
        fsm.set_wanted_level(3);
        fsm.apply_annotation(
            r#"{
                "threat_tags": ["持枪", "危险"],
                "suspects_count_label": "两名嫌犯",
                "suspects_count_en": "Two suspects",
                "major_event": {"title": "武装嫌犯", "detail": "增援"}
            }"#,
            None,
            None,
            0.0,
        );
        let zh = fsm.snapshot();
        assert_eq!(zh.threat_tags, vec!["持枪", "危险"]);
        assert_eq!(zh.suspects_count_label.as_deref(), Some("两名嫌犯"));
        assert_eq!(zh.major_event.title, "武装嫌犯");
        assert_eq!(zh.major_event.detail, "增援");

        fsm.set_locale(Locale::Ja);
        let ja = fsm.snapshot();
        assert_eq!(
            ja.threat_tags,
            vec![
                Locale::Ja.text(Message::TagGun),
                Locale::Ja.text(Message::TagDangerous)
            ]
        );
        assert_eq!(ja.suspects_count_label.as_deref(), Some("Two suspects"));
        assert_eq!(ja.major_event.title, Locale::Ja.text(Message::TagArmed));
        assert_eq!(ja.major_event.detail, "増援");

        fsm.set_locale(Locale::En);
        let en = fsm.snapshot();
        assert_eq!(
            en.threat_tags,
            vec![
                Locale::En.text(Message::TagGun),
                Locale::En.text(Message::TagDangerous)
            ]
        );
        assert_eq!(en.suspects_count_label.as_deref(), Some("Two suspects"));
        assert_eq!(en.major_event.title, Locale::En.text(Message::TagArmed));
        assert_eq!(en.major_event.detail, "Backup");
    }

    #[test]
    fn is_urgent_recognizes_english_and_unit_key_tactical_variants() {
        let mut fsm = PoliceDispatchFsm::with_locale(PoliceLayoutConfig::default(), Locale::En);
        fsm.set_wanted_level(4);
        fsm.apply_annotation(
            r#"{"effects":[
                {"target":"deployment","values":{"unit":"air-1","unitKey":"police_helicopter","stage":"en_route"}},
                {"target":"deployment","values":{"unit":"Heli-2","stage":"dispatched"}},
                {"target":"deployment","values":{"unit":"NOOSE","stage":"ordered"}},
                {"target":"deployment","values":{"unit":"tactical_team","stage":"dispatched"}},
                {"target":"deployment","values":{"unit":"Patrol-5","stage":"dispatched"}}
            ]}"#,
            None,
            None,
            0.0,
        );
        let deps = fsm.snapshot().deployments;
        assert!(deps[0].is_urgent);
        assert!(deps[1].is_urgent);
        assert!(deps[2].is_urgent);
        assert!(deps[3].is_urgent);
        assert!(!deps[4].is_urgent);
    }

    #[test]
    fn multilingual_quality_possible_site_zh_hant_finishes_word_order_and_backup() {
        // 1. No double "possible" on possible_incident_site in DE/RU/JA/KO/PL
        for locale in [Locale::De, Locale::Ru, Locale::Ja, Locale::Ko, Locale::Pl] {
            let mut fsm = PoliceDispatchFsm::with_locale(PoliceLayoutConfig::default(), locale);
            fsm.set_wanted_level(2);
            fsm.apply_annotation(
                r#"{"effects":[
                    {"target":"location","values":{"role":"possible_incident_site","place":"Dock"},"qualifiers":{"certainty":"possible"}}
                ]}"#,
                None,
                None,
                0.0,
            );
            let loc = fsm.snapshot().location_text.unwrap();
            let prefix = locale.text(Message::QualifierPossible);
            assert!(
                !loc.starts_with(&format!("{prefix} ")),
                "{locale:?} duplicated qualifier in '{loc}'"
            );
            assert!(
                loc.starts_with(locale.text(Message::LocPossibleIncident)),
                "{locale:?}: '{loc}'"
            );
        }

        // 2. ZhHant uses traditional characters for vehicle_color, assignment_place, and witness filter
        {
            let mut fsm =
                PoliceDispatchFsm::with_locale(PoliceLayoutConfig::default(), Locale::ZhHant);
            fsm.set_wanted_level(3);
            fsm.apply_annotation(
                r#"{"effects":[
                    {"target":"mobility","values":{"mode":"car","colorKey":"light blue"}},
                    {"target":"deployment","values":{"unit":"增援","stage":"en_route"}},
                    {"target":"location","values":{"role":"police_origin","place":"警局"}},
                    {"target":"majorEvent","values":{"kind":"officer_injured","detail":"報警人稱現場混亂"},"qualifiers":{"evidence_source":"witness"}}
                ]}"#,
                None,
                None,
                0.0,
            );
            let s = fsm.snapshot();
            assert_eq!(s.mobility_text.as_deref(), Some("駕車 · 淺藍色"));
            assert_eq!(s.deployments[0].direction.as_deref(), Some("從警局出發"));
            assert_eq!(s.major_event.detail, "報警人稱現場混亂");
            assert_eq!(
                vehicle_color(Locale::ZhHant, "wrapped").as_deref(),
                Some("貼膜")
            );
            assert_eq!(
                vehicle_color(Locale::ZhHant, "silver").as_deref(),
                Some("銀色")
            );
            assert_eq!(
                vehicle_color(Locale::ZhHant, "red").as_deref(),
                Some("紅色")
            );
            assert_eq!(
                vehicle_color(Locale::ZhHant, "yellow").as_deref(),
                Some("黃色")
            );
            assert_eq!(
                vehicle_color(Locale::ZhHant, "green").as_deref(),
                Some("綠色")
            );
        }

        // 3. Special vehicle finishes localized in all 15 locales without English fallback
        for key in ["brightly colored", "multi-colored", "branded", "wrapped"] {
            let en = vehicle_color(Locale::En, key).unwrap();
            for &locale in &Locale::ALL {
                let val = vehicle_color(locale, key).unwrap();
                assert!(!val.is_empty());
                if locale != Locale::En {
                    assert_ne!(val, en, "{locale:?} fell back to English for {key}");
                }
            }
        }

        // 4. Unknown snake_case stage is humanized
        assert_eq!(
            deployment_label(Locale::En, "setting_perimeter"),
            "Setting Perimeter"
        );

        // 5. Post-nominal color order in FR/ES/IT/PT/TH
        for (locale, expected) in [
            (Locale::Fr, "Veste Rouge"),
            (Locale::Es, "Chaqueta Rojo"),
            (Locale::It, "Giacca Rosso"),
            (Locale::PtBr, "Jaqueta Vermelho"),
            (Locale::Th, "Jacket แดง"),
        ] {
            let item = match locale {
                Locale::Fr => json!({"description": "Veste", "colorKey": "red"}),
                Locale::Es => json!({"description": "Chaqueta", "colorKey": "red"}),
                Locale::It => json!({"description": "Giacca", "colorKey": "red"}),
                Locale::PtBr => json!({"description": "Jaqueta", "colorKey": "red"}),
                Locale::Th => json!({"description": "Jacket", "colorKey": "red"}),
                _ => unreachable!(),
            };
            assert_eq!(clothing_desc(locale, &item), expected, "{locale:?}");
        }

        // 6. Backup unit is distinct from patrol car in English
        assert_eq!(localize_free_text(Locale::En, "增援"), "Backup");
        assert_ne!(
            localize_free_text(Locale::En, "增援"),
            localize_free_text(Locale::En, "巡逻车")
        );
    }
}
