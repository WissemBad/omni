//! Which body slot an outfit part fills, read from the game's own catalogue.
//!
//! An outfit part is an instance of a part template that lives in a catalogue folder of the game, and that folder is the
//! game's classification: `.../parts_average/apparel/upperbody_l01.template` (shirts), `upperbody_l02` (what goes over
//! them), `lowerbody`, `footwear`, `handwear`, `neckwear`, `fullbody`, `hair`, `beard`, `heads`, `body/body_parts` (the
//! skin of arms, torso and legs), `attachables/helmets|hats|glasses|earwear`...  Only the parts of an outfit-specific
//! kit (`.../kits/<mission>/kit_*`, `..._kit_<name>`) are not filed by the catalogue: their first word names the garment
//! (`jacket_kit_arrowhead`, `gloves_kit_x`), which is read the same way.

/// (key, bodygroup name in GMod), in the order the bodygroups are listed.
pub const SLOTS: [(&str, &str); 21] = [
    ("head", "Head"),
    ("hair", "Hair"),
    ("beard", "Beard"),
    ("headwear", "Headwear"),
    ("eyewear", "Eyewear"),
    ("earwear", "Earwear"),
    ("neckwear", "Neckwear"),
    ("body_torso", "Torso skin"),
    ("top1", "Shirt"),
    ("top2", "Outerwear"),
    ("fullbody", "Full body"),
    ("vest", "Vest"),
    ("back", "Back"),
    ("body_arms", "Arms"),
    ("hands", "Gloves"),
    ("waist", "Belt"),
    ("legs", "Pants"),
    ("body_legs", "Legs skin"),
    ("feet", "Shoes"),
    ("body_hair", "Body hair"),
    ("accessories", "Accessories"),
];

/// Folder of the part template -> slot, the first that matches wins.
const FOLDERS: [(&str, &str); 22] = [
    ("/heads/", "head"),
    ("/head/", "head"),
    ("/hair/", "hair"),
    ("/beard/", "beard"),
    ("body_hair", "body_hair"),
    ("/apparel/footwear", "feet"),
    ("/apparel/lowerbody", "legs"),
    ("/apparel/upperbody_l01", "top1"),
    ("/apparel/upperbody_l02", "top2"),
    ("/apparel/upperbody", "top2"),
    ("/apparel/neckwear", "neckwear"),
    ("/apparel/handwear", "hands"),
    ("/apparel/headwear", "headwear"),
    ("/apparel/earwear", "earwear"),
    ("/apparel/fullbody", "fullbody"),
    ("/apparel/waistwear", "waist"),
    ("/apparel/rings", "accessories"),
    ("/apparel/suit_accessories", "accessories"),
    ("/attachables/helmets", "headwear"),
    ("/attachables/hats", "headwear"),
    ("/attachables/glasses", "eyewear"),
    ("/attachables/earwear", "earwear"),
];

/// First word of a garment name -> slot (kits, attachables, anything the catalogue does not file).
const WORDS: [(&str, &str); 116] = [
    ("head", "head"),
    ("hair", "hair"),
    ("fhair", "beard"),
    ("beard", "beard"),
    ("moustache", "beard"),
    ("mustache", "beard"),
    ("beanie", "headwear"),
    ("balaclava", "headwear"),
    ("cap", "headwear"),
    ("hat", "headwear"),
    ("helmet", "headwear"),
    ("headset", "headwear"),
    ("headwear", "headwear"),
    ("headwrap", "headwear"),
    ("beret", "headwear"),
    ("bandana", "headwear"),
    ("mask", "headwear"),
    ("hood", "headwear"),
    ("headband", "headwear"),
    ("turban", "headwear"),
    ("scarf", "neckwear"),
    ("glasses", "eyewear"),
    ("goggles", "eyewear"),
    ("earpiece", "earwear"),
    ("earrings", "earwear"),
    ("earring", "earwear"),
    ("tie", "neckwear"),
    ("snood", "neckwear"),
    ("durag", "headwear"),
    ("arms", "body_arms"),
    ("arm", "body_arms"),
    ("legs", "body_legs"),
    ("leg", "body_legs"),
    ("legguards", "legs"),
    ("bowtie", "neckwear"),
    ("necklace", "neckwear"),
    ("collar", "neckwear"),
    ("shirt", "top1"),
    ("tshirt", "top1"),
    ("tanktop", "top1"),
    ("top", "top1"),
    ("blouse", "top1"),
    ("polo", "top1"),
    ("sweater", "top1"),
    ("turtleneck", "top1"),
    ("raglan", "top1"),
    ("undershirt", "top1"),
    ("bra", "top1"),
    ("bikini", "top1"),
    ("jacket", "top2"),
    ("coat", "top2"),
    ("blazer", "top2"),
    ("hoodie", "top2"),
    ("parka", "top2"),
    ("cardigan", "top2"),
    ("labcoat", "top2"),
    ("trenchcoat", "top2"),
    ("apron", "top2"),
    ("uniform", "top2"),
    ("torso", "top2"),
    ("waistcoat", "top2"),
    ("vest", "vest"),
    ("bodyarmor", "vest"),
    ("bodyarmour", "vest"),
    ("armor", "vest"),
    ("armour", "vest"),
    ("chestrig", "vest"),
    ("harness", "vest"),
    ("plate", "vest"),
    ("dress", "fullbody"),
    ("jumpsuit", "fullbody"),
    ("flightsuit", "fullbody"),
    ("divingsuit", "fullbody"),
    ("suit", "fullbody"),
    ("tunic", "fullbody"),
    ("kimono", "fullbody"),
    ("overalls", "fullbody"),
    ("robe", "fullbody"),
    ("costume", "fullbody"),
    ("backpack", "back"),
    ("bckpck", "back"),
    ("bag", "back"),
    ("bags", "back"),
    ("pack", "back"),
    ("quiver", "back"),
    ("gloves", "hands"),
    ("glove", "hands"),
    ("gauntlets", "hands"),
    ("rings", "accessories"),
    ("ring", "accessories"),
    ("watch", "accessories"),
    ("bracelet", "accessories"),
    ("belt", "waist"),
    ("holster", "waist"),
    ("pouch", "waist"),
    ("pants", "legs"),
    ("jeans", "legs"),
    ("shorts", "legs"),
    ("skirt", "legs"),
    ("trousers", "legs"),
    ("sweatpants", "legs"),
    ("leggings", "legs"),
    ("tights", "legs"),
    ("stockings", "legs"),
    ("cargo", "legs"),
    ("boots", "feet"),
    ("boot", "feet"),
    ("shoes", "feet"),
    ("shoe", "feet"),
    ("sneakers", "feet"),
    ("sneaker", "feet"),
    ("trainers", "feet"),
    ("sandals", "feet"),
    ("loafers", "feet"),
    ("socks", "feet"),
    ("sock", "feet"),
];

/// The slot key of a part from its catalogue folder (`template`: the part template's path) and its name.
pub fn slot_of(template: &str, label: &str) -> &'static str {
    let low = template.to_lowercase().replace('\\', "/");
    let label = label.to_lowercase();
    let mut words = label
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|w| !w.is_empty());
    if low.contains("/body_parts") {
        return match words.next() {
            Some("arms" | "arm") => "body_arms",
            Some("legs" | "leg") => "body_legs",
            _ => "body_torso",
        };
    }
    if let Some((_, slot)) = FOLDERS.iter().find(|(f, _)| low.contains(f)) {
        return slot;
    }
    // outfit-specific kits and anything else: the first word that names a garment (`jacket_kit_x`, `kit_x_pants`)
    let words: Vec<&str> = words.collect();
    let exact = |w: &&str| WORDS.iter().find(|(k, _)| k == w);
    let close = |w: &&str| WORDS.iter().find(|(k, _)| k.len() > 3 && w.starts_with(k));
    words
        .iter()
        .find_map(exact)
        .or_else(|| words.iter().find_map(close))
        .map_or("accessories", |(_, s)| s)
}

pub fn slot_index(template: &str, label: &str) -> usize {
    let slot = slot_of(template, label);
    SLOTS.iter().position(|(k, _)| *k == slot).unwrap_or(SLOTS.len() - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(folder: &str, name: &str) -> &'static str {
        let base = "[assembly:/_knt/characters/templates/actors/fem_reg/parts_average";
        slot_of(
            &format!("{base}/{folder}.template?/{name}.entitytemplate].entitytype"),
            name,
        )
    }

    #[test]
    fn the_catalogue_folder_decides() {
        for (folder, name, slot) in [
            ("apparel/upperbody_l01", "shirt_dress_2btnopen_rldslv_tkd", "top1"),
            ("apparel/upperbody_l02", "coat_lab_rldslv_open", "top2"),
            ("apparel/lowerbody", "pants_dress_wide", "legs"),
            ("apparel/footwear", "shoes_lowheel_pumps", "feet"),
            ("body/body_parts", "arms_elbow_hand", "body_arms"),
            ("body/body_parts", "legs_noheel_ankle_shoe", "body_legs"),
            ("body/body_parts", "torso_neck_waist_front", "body_torso"),
            ("heads/heads", "head_young_indian_04", "head"),
            ("hair/hair", "hair_updo_bunlow", "hair"),
            ("apparel/earwear", "earrings_rhinestone_2row", "earwear"),
        ] {
            assert_eq!(part(folder, name), slot, "{name}");
        }
    }

    #[test]
    fn kit_parts_are_read_by_their_garment_word() {
        for (name, slot) in [
            ("jacket_kit_arrowhead_mercenary", "top2"),
            ("pants_kit_arrowhead_mercenary", "legs"),
            ("gloves_kit_arrowhead_mercenary", "hands"),
            ("vest_kit_arrowhead_mercenary", "vest"),
            ("beanie_kit_arrowhead_mercenary", "headwear"),
            ("boots_kit_global_x", "feet"),
            ("kit_clover_hostages_pants", "legs"),
            ("watch_kit_pepper", "accessories"),
            ("mystery_thing", "accessories"),
        ] {
            assert_eq!(
                slot_of("/kits/clover/kit_clover_arrowhead.template?/x", name),
                slot,
                "{name}"
            );
        }
    }

    #[test]
    fn every_slot_of_the_tables_exists() {
        for (_, s) in FOLDERS.iter().chain(&WORDS) {
            assert!(SLOTS.iter().any(|(k, _)| k == s), "{s}");
        }
    }
}
