//! How long it takes to make a list of the installed fonts as cosmic-text's users do, and to look for the weights of each font as
//! cosmic-text 0.19 does for each new kind of text (`FontMatchKey::new`). Prints ms, each lap by itself.
use skrifa::MetadataProvider;
use std::time::Instant;

fn weights(db: &fontdb::Database, weight: u16) -> (usize, usize) {
    let (mut opened, mut variable) = (0, 0);
    for face in db.faces().filter(|face| face.weight.0 != weight) {
        opened += 1;
        let hit = db.with_face_data(face.id, |data, index| {
            let font = skrifa::FontRef::from_index(data, index).ok()?;
            let axis = font.axes().get_by_tag(skrifa::Tag::new(b"wght"))?;
            Some(weight as f32 >= axis.min_value() && weight as f32 <= axis.max_value())
        });
        variable += usize::from(hit == Some(Some(true)));
    }
    (opened, variable)
}

fn main() {
    let laps = std::env::args().nth(1).and_then(|n| n.parse().ok()).unwrap_or(5);
    for lap in 1..=laps {
        let start = Instant::now();
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let list = start.elapsed().as_secs_f64() * 1e3;
        let files: std::collections::HashSet<_> = db.faces().filter_map(|face| match &face.source {
            fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => Some(path.clone()),
            _ => None,
        }).collect();
        let bytes: u64 = files.iter().filter_map(|path| std::fs::metadata(path).ok()).map(|m| m.len()).sum();
        let mut out = format!("lap {lap}: {} files, {} faces, {:.0} MB; list {list:.1} ms", files.len(), db.len(), bytes as f64 / 1e6);
        for weight in [400, 700] {
            let start = Instant::now();
            let (opened, variable) = weights(&db, weight);
            out += &format!("; weight {weight}: {opened} opened, {variable} fit, {:.1} ms", start.elapsed().as_secs_f64() * 1e3);
        }
        let start = Instant::now();
        let ids: Vec<_> = db.faces().filter(|face| face.monospaced).map(|face| face.id).collect();
        out += &format!("; {} fixed-width ({:.2} ms)", ids.len(), start.elapsed().as_secs_f64() * 1e3);
        println!("{out}");
    }
}
