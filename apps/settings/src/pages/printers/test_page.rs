//! A small vector PDF: crisp at printer resolution, with no runtime fonts or files.
use std::fmt::Write;

pub fn render(width_mm: f64, height_mm: f64) -> Vec<u8> {
    let (width, height) = (width_mm * 72.0 / 25.4, height_mm * 72.0 / 25.4);
    let margin = 36.0_f64.min(width.min(height) * 0.1);
    let scale = ((width - 2.0 * margin) / 500.0).min((height - 2.0 * margin) / 680.0);
    let (x, y) = (
        (width - 500.0 * scale) / 2.0,
        (height - 680.0 * scale) / 2.0,
    );
    let mut content = format!("q {scale:.6} 0 0 {scale:.6} {x:.4} {y:.4} cm\n");
    content.push_str(include_str!("test_page_art.txt"));
    for (index, (label, color)) in [
        ("CYAN", "1 0 0 0"),
        ("MAGENTA", "0 1 0 0"),
        ("YELLOW", "0 0 1 0"),
        ("BLACK", "0 0 0 1"),
        ("RED", "0 1 1 0"),
        ("GREEN", "1 0 1 0"),
        ("BLUE", "1 1 0 0"),
    ]
    .iter()
    .enumerate()
    {
        let x = index * 72;
        writeln!(content, "{color} k {x} 190 68 32 re f").unwrap();
        text(&mut content, x as f64, 175.0, 8.0, label);
    }
    for index in 0..11 {
        let x = index as f64 * 45.5;
        let gray = index as f64 / 10.0;
        writeln!(
            content,
            "{gray:.1} g {x:.1} 112 44 28 re f 0.6 G 0.3 w {x:.1} 112 44 28 re S"
        )
        .unwrap();
        text(
            &mut content,
            x,
            99.0,
            8.0,
            &format!("{}%", 100 - index * 10),
        );
    }
    for (index, weight) in [0.25, 0.5, 1.0, 2.0].iter().enumerate() {
        let y = 65.0 - index as f64 * 12.0;
        writeln!(content, "0 G {weight} w 0 {y} m 185 {y} l S").unwrap();
        text(&mut content, 198.0, y - 2.0, 8.0, &format!("{weight} pt"));
    }
    text(
        &mut content,
        295.0,
        64.0,
        8.0,
        "Small type: the quick brown fox.",
    );
    text(&mut content, 295.0, 47.0, 10.0, "0123456789  Aa Bb Cc");
    text(
        &mut content,
        295.0,
        26.0,
        12.0,
        "A little seed. A fresh page.",
    );
    content.push_str("Q\n");

    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width:.4} {height:.4}] /Resources << /Font << /F1 4 0 R /F2 5 0 R >> >> /Contents 6 0 R >>"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".into(),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
        "<< /Title (SeedDesk - A little seed, a fresh page) /Creator (SeedDesk Printer Control) >>".into(),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0];
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for offset in &offsets[1..] {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 7 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    pdf
}

fn text(content: &mut String, x: f64, y: f64, size: f64, label: &str) {
    // All labels are fixed ASCII or generated numeric values, never user content.
    writeln!(
        content,
        "0 g BT /F1 {size} Tf {x:.1} {y:.1} Td ({label}) Tj ET"
    )
    .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_sizes_and_pdf_cross_references_match_the_rendered_bytes() {
        for (w, h, expected) in [
            (210.0, 297.0, "595.2756 841.8898"),
            (215.9, 279.4, "612.0000 792.0000"),
            (148.0, 210.0, "419.5276 595.2756"),
        ] {
            let pdf = String::from_utf8(render(w, h)).unwrap();
            assert!(pdf.contains(&format!("/MediaBox [0 0 {expected}]")));
            assert!(pdf.contains("/Count 1"));
            assert!(pdf.contains("(SeedDesk)"));
            let start = pdf
                .rsplit_once("startxref\n")
                .unwrap()
                .1
                .lines()
                .next()
                .unwrap()
                .parse::<usize>()
                .unwrap();
            assert!(pdf[start..].starts_with("xref\n"));
            for (i, line) in pdf[start..].lines().skip(3).take(7).enumerate() {
                let offset: usize = line[..10].parse().unwrap();
                assert!(pdf[offset..].starts_with(&format!("{} 0 obj\n", i + 1)));
            }
            let (prefix, stream) = pdf.split_once("stream\n").unwrap();
            let length = prefix
                .rsplit_once("/Length ")
                .unwrap()
                .1
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<usize>()
                .unwrap();
            assert!(stream[length..].starts_with("endstream"));
        }
    }
}
