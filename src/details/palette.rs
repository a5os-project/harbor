//! Sample the already decoded image. Pick frequent colors with enough
//! separation to keep small accents alongside broad areas of similar color.
use gtk::{
    gdk_pixbuf::{InterpType, Pixbuf},
    prelude::*,
};

type Color = [u8; 3];

fn colors(image: &Pixbuf) -> Vec<Color> {
    let Some(small) = image.scale_simple(56, 56, InterpType::Bilinear) else {
        return vec![];
    };
    let bytes = small.read_pixel_bytes();
    let mut bins = std::collections::BTreeMap::<Color, [u32; 4]>::new();
    for row in bytes.chunks(small.rowstride() as usize) {
        for pixel in row.chunks_exact(small.n_channels() as usize).take(56) {
            if pixel.get(3).is_some_and(|&a| a < 160) {
                continue;
            }
            let key = [pixel[0] >> 4, pixel[1] >> 4, pixel[2] >> 4];
            let entry = bins.entry(key).or_default();
            entry[3] += 1;
            for k in 0..3 {
                entry[k] += u32::from(pixel[k]);
            }
        }
    }
    let candidates: Vec<_> = bins
        .into_values()
        .map(|[r, g, b, n]| ([(r / n) as u8, (g / n) as u8, (b / n) as u8], n))
        .collect();
    let mut chosen = Vec::<Color>::new();
    for _ in 0..6 {
        let best = candidates
            .iter()
            .filter_map(|(rgb, count)| {
                let d2 = chosen
                    .iter()
                    .map(|other| {
                        (0..3)
                            .map(|k| u32::from(rgb[k].abs_diff(other[k])).pow(2))
                            .sum::<u32>()
                    })
                    .min()
                    .unwrap_or(3 * 255 * 255);
                (d2 > 32 * 32).then_some((d2 * count.isqrt(), *rgb))
            })
            .max();
        let Some((_, color)) = best else { break };
        chosen.push(color);
    }
    chosen.sort_by_key(|[r, g, b]| u32::from(*r) * 3 + u32::from(*g) * 6 + u32::from(*b));
    chosen
}

pub(super) fn swatches(image: &Pixbuf) -> Option<gtk::Box> {
    let colors = colors(image);
    if colors.is_empty() {
        return None;
    }
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    row.set_margin_top(4);
    row.set_homogeneous(true);
    for [r, g, b] in colors {
        let hex = format!("#{r:02X}{g:02X}{b:02X}");
        let swatch = gtk::DrawingArea::builder().content_height(26).build();
        swatch.set_draw_func(move |_, ctx, _, _| {
            ctx.set_source_rgb(r as f64 / 255., g as f64 / 255., b as f64 / 255.);
            let _ = ctx.paint();
        });
        let chip = gtk::Button::builder()
            .child(&swatch)
            .hexpand(true)
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["harbor-swatch"])
            .tooltip_text(format!("Copy {hex}"))
            .focus_on_click(false)
            .action_name("win.copy-color")
            .action_target(&hex.to_variant())
            .build();
        chip.connect_clicked(|button| {
            if let Some(menu) = button
                .ancestor(gtk::Popover::static_type())
                .and_downcast::<gtk::Popover>()
            {
                menu.popdown();
            }
        });
        row.append(&chip);
    }
    Some(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn omit_transparent_pixels_and_collapse_repeated_colors() {
        let image = Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 7, 9).unwrap();
        image.fill(0x12345600);
        assert!(colors(&image).is_empty());
        image.fill(0x123456ff);
        assert_eq!(colors(&image), [[0x12, 0x34, 0x56]]);
    }
}
