//! Readable identity of an outfit family: where it belongs, what it is, and what the game itself calls it.
//!
//! A family is named `<kind>_<mission>_<role>_<title...>_<body>` (`outfit_bluebell_civ_greenway_elevator_male_reg`).
//! Two spellings break the plain reading: James Bond's outfits put `hero_bond` anywhere after the mission
//! (`..._ivy_nojacket_hero_bond_...`) and rewards are prefixed `reward_` (`outfit_reward_dahlia_hero_bond`). The game
//! also keeps an enumeration of Bond's outfit variations (`bond_outfit_variations`, an ENUM resource): a family whose
//! normalised name equals a member is tagged with that member and its index.

use std::collections::{HashMap, HashSet};

use omni_formats::schema::EnumDef;

use crate::text::rx;

rx!(rx_member, r"(?i)^bond_v?\d+_(.*)$");
rx!(rx_reward, r"(?i)^reward_");

fn norm(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

fn tokens<'a>(family: &'a str, body: &str) -> Vec<&'a str> {
    let head = match family.rfind(body) {
        Some(i) if !body.is_empty() => &family[..i],
        _ => family,
    };
    head.split('_').filter(|t| !t.is_empty()).collect()
}

/// Mission codenames: the first word after the kind in at least three families.
pub fn known_missions<'a>(families: impl Iterator<Item = (&'a str, &'a str)>) -> HashSet<String> {
    let mut count: HashMap<&str, usize> = HashMap::new();
    for (f, body) in families {
        if let Some(m) = tokens(f, body).get(1) {
            if !["reward", "global", "hero"].contains(m) {
                *count.entry(m).or_default() += 1;
            }
        }
    }
    count
        .into_iter()
        .filter(|(_, n)| *n >= 3)
        .map(|(m, _)| m.to_string())
        .collect()
}

#[derive(Debug, Default, PartialEq)]
pub struct Family {
    pub kind: String,
    pub mission: String,
    pub role: String,
    pub title: String,
    pub reward: bool,
    pub bond: bool,
}

pub fn split_family(family: &str, body: &str, missions: &HashSet<String>) -> Family {
    let toks = tokens(family, body);
    let kind = toks.first().copied().unwrap_or("");
    let mut rest: Vec<&str> = toks.iter().skip(1).copied().collect();
    if rest.first() == Some(&"reward") {
        rest.remove(0);
        if !rest.first().is_some_and(|m| missions.contains(*m)) {
            rest.insert(0, "reward"); // a reward of no mission: kept under a mission of its own
        }
    }
    let mission = if rest.is_empty() { "" } else { rest.remove(0) };
    let bond = rest.windows(2).position(|w| w == ["hero", "bond"]);
    let (role, title) = if let Some(i) = bond {
        rest.drain(i..i + 2);
        rest.insert(0, "bond");
        ("hero", rest.join(" "))
    } else if rest.len() > 1 {
        (rest[0], rest[1..].join(" "))
    } else {
        ("", rest.join(" "))
    };
    let shown = [title.trim(), mission, family].into_iter().find(|t| !t.is_empty());
    Family {
        kind: kind.into(),
        role: role.into(),
        title: shown.unwrap_or("").into(),
        mission: mission.into(),
        reward: toks.contains(&"reward"),
        bond: bond.is_some(),
    }
}

/// Normalised variation name -> member of the game's `bond_outfit_variations`.
pub fn bond_variations(def: Option<&EnumDef>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (member, _) in def.into_iter().flat_map(|d| &d.members) {
        if let Some(m) = rx_member().captures(member) {
            out.entry(norm(&rx_reward().replace(&m[1], "")))
                .or_insert_with(|| member.clone());
        }
    }
    out
}

/// The enumeration member that names a Bond outfit family, when its name equals one exactly.
pub fn variation_of<'a>(family: &str, body: &str, variations: &'a HashMap<String, String>) -> Option<&'a String> {
    let toks: String = tokens(family, body)
        .into_iter()
        .skip(1)
        .filter(|t| !["hero", "bond", "reward"].contains(t))
        .collect();
    variations.get(&norm(&toks))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(f: &str) -> Family {
        split_family(f, "male_reg", &HashSet::from(["bluebell".into()]))
    }

    #[test]
    fn missions_need_three_families() {
        let f = [
            ("outfit_bluebell_civ_greenway_male_reg", "male_reg"),
            ("outfit_bluebell_civ_isola_fem_reg", "fem_reg"),
            ("outfit_bluebell_brute_x_male_reg", "male_reg"),
            ("outfit_ivy_x_male_reg", "male_reg"),
        ];
        assert_eq!(known_missions(f.into_iter()), HashSet::from(["bluebell".into()]));
    }

    #[test]
    fn names_are_read_into_mission_role_title() {
        for (family, mission, role, title, reward, bond) in [
            (
                "outfit_bluebell_civ_greenway_elevator_male_reg",
                "bluebell",
                "civ",
                "greenway elevator",
                false,
                false,
            ),
            // James Bond's outfits say hero_bond wherever it falls; the title keeps the rest
            (
                "outfit_ivy_nojacket_wet_hero_bond_male_reg",
                "ivy",
                "hero",
                "bond nojacket wet",
                false,
                true,
            ),
            (
                "outfit_clover_hero_bond_male_reg",
                "clover",
                "hero",
                "bond",
                false,
                true,
            ),
            // a reward keeps its mission when it names one, else it is a mission of its own
            (
                "outfit_reward_bluebell_hero_bond_male_reg",
                "bluebell",
                "hero",
                "bond",
                true,
                true,
            ),
            (
                "outfit_reward_golden_anchor_hero_bond_male_reg",
                "reward",
                "hero",
                "bond golden anchor",
                true,
                true,
            ),
        ] {
            let want = Family {
                kind: "outfit".into(),
                mission: mission.into(),
                role: role.into(),
                title: title.into(),
                reward,
                bond,
            };
            assert_eq!(split(family), want);
        }
        assert_eq!(split_family("", "", &HashSet::new()).title, "");
    }

    #[test]
    fn a_variation_matches_only_an_equal_name() {
        let def = EnumDef {
            name: "bond_outfit_variations".into(),
            members: [
                "bond_00_Pepper",
                "bond_v99_gildedsuit",
                "bond_v75_REWARD_tux_purple",
                "undefined",
            ]
            .map(|m| (m.to_string(), 0))
            .to_vec(),
            legacy: vec![],
        };
        let v = bond_variations(Some(&def));
        assert_eq!(v.len(), 3);
        let of = |f: &str| variation_of(f, "male_reg", &v).map(String::as_str);
        assert_eq!(of("outfit_pepper_hero_bond_male_reg"), Some("bond_00_Pepper"));
        assert_eq!(
            of("outfit_reward_hero_bond_tux_purple_male_reg"),
            Some("bond_v75_REWARD_tux_purple")
        );
        assert_eq!(of("outfit_pepper_hero_bond_dirty_male_reg"), None);
    }
}
