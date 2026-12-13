//! [`DialogueSystem`] — ticks every [`DialogueBox`]'s typewriter and renders the active box
//! (speaker + revealed text + choices/hint + optional portrait) as screen-space UI.

use crate::ecs::{System, World};
use crate::locale::LocaleResource;
use crate::renderer::{DrawImage, DrawText, TextQueue, UiImageQueue};
use crate::resources::ViewportSize;

use super::{DialogueBox, DialogueStyle, DialogueVars};

/// Ticks every [`DialogueBox`]'s typewriter and renders the active box (speaker + revealed text +
/// an advance hint) as screen-space text near the bottom of the viewport. When a box sets a
/// [`portrait`](DialogueBox::portrait) (e.g. via [`with_portrait`](DialogueBox::with_portrait)),
/// the speaker's image is drawn to the left through the UI image queue and the text shifts right
/// to clear it.
///
/// Input-agnostic: the game advances a box by calling [`DialogueBox::advance`]. Rendering is
/// text + optional portrait (no background panel) so it composes with whatever box art the game
/// draws.
pub struct DialogueSystem;

impl System for DialogueSystem {
    fn run(&mut self, world: &mut World, dt: f32) {
        // 0. Resolve localized boxes against the current locale before ticking, so a live
        //    `set_locale` retranslates them. `resolve` needs both `&mut DialogueBox` (query_mut)
        //    and `&LocaleResource`, so clone the resource first to release the world borrow. Only
        //    runs when a `LocaleResource` exists, and `resolve` is a no-op for literal boxes.
        //
        //    Guarded on there actually being a localized box: `LocaleResource` owns every
        //    translated string in the game, so cloning it unconditionally meant a deep clone of
        //    the entire locale table EVERY FRAME — paid in full by games with no dialogue on
        //    screen, and even by games with no localized dialogue at all. The probe is a
        //    read-only query with no allocation.
        let needs_locale = world
            .query::<DialogueBox>()
            .any(|(_, d)| d.needs_locale_resolve());
        if needs_locale {
            if let Some(locale) = world.resource::<LocaleResource>().cloned() {
                for (_e, d) in world.query_mut::<DialogueBox>() {
                    d.resolve(&locale);
                }
            }
        }

        // 1. Advance every dialogue box's typewriter (Phase-3 mutable query — no collect).
        for (_e, d) in world.query_mut::<DialogueBox>() {
            d.tick(dt);
        }

        // 2. Build what to draw for the active boxes. Style and variables are read where they are
        // (both absent: the defaults), so the only copies are the strings the queue must own.
        let no_style;
        let style = match world.resource::<DialogueStyle>() {
            Some(style) => style,
            // Allocates the default hint label — only in a world that registered no style.
            None => {
                if !world.query::<DialogueBox>().any(|(_, d)| !d.is_finished()) {
                    return;
                }
                no_style = DialogueStyle::default();
                &no_style
            }
        };
        let no_vars = DialogueVars::default();
        let vars = world.resource::<DialogueVars>().unwrap_or(&no_vars);
        let (vw, vh) = world
            .resource::<ViewportSize>()
            .map(|v| (v.width, v.height))
            .unwrap_or((style.fallback_viewport.x, style.fallback_viewport.y));
        let draw_images = world.resource::<UiImageQueue>().is_some();
        let draw_text = world.resource::<TextQueue>().is_some();

        // Render near the bottom of the screen, driven by `style`.
        let mut images: Vec<DrawImage> = Vec::new();
        let mut texts: Vec<DrawText> = Vec::new();
        for (_e, d) in world.query::<DialogueBox>() {
            if d.is_finished() {
                continue;
            }
            // A box with a `portrait` draws a square image on the left and shifts its text right
            // to clear it; a box without one keeps the no-portrait left margin.
            let x0 = match &d.portrait {
                Some(handle) => {
                    if draw_images {
                        images.push(DrawImage::with_handle(
                            style.portrait_x,
                            vh - style.portrait_bottom_offset,
                            style.portrait_size,
                            style.portrait_size,
                            handle.clone(),
                        ));
                    }
                    style.portrait_x + style.portrait_size + style.portrait_text_gap
                }
                None => style.text_margin,
            };
            if !draw_text {
                continue;
            }
            if !d.speaker.is_empty() {
                texts.push(DrawText::new(
                    d.speaker.as_str(),
                    crate::Vec2::new(x0, vh - style.speaker_bottom_offset),
                    style.speaker_font_size,
                    style.speaker_color,
                ));
            }
            texts.push(
                DrawText::new(
                    d.visible_text(),
                    crate::Vec2::new(x0, vh - style.body_bottom_offset),
                    style.body_font_size,
                    style.body_color,
                )
                .with_bounds(crate::Vec2::new(vw - 2.0 * x0, style.body_height)),
            );
            // Visible (cond-passing) choice labels, already resolved into `text` by step 0.
            let mut y = vh - style.choice_bottom_offset;
            let mut choosing = false;
            for (i, choice) in d.available_choices(vars).enumerate() {
                choosing = true;
                texts.push(DrawText::new(
                    format!("{}. {}", i + 1, choice.text),
                    crate::Vec2::new(x0 + style.choice_indent, y),
                    style.choice_font_size,
                    style.choice_color,
                ));
                y += style.choice_line_step;
            }
            // A pending decision's numbered list replaces the advance hint.
            if !choosing && d.line_fully_revealed() {
                texts.push(DrawText::new(
                    style.hint_label.as_str(),
                    crate::Vec2::new(vw - style.hint_right_offset, vh - style.hint_bottom_offset),
                    style.hint_font_size,
                    style.hint_color,
                ));
            }
        }

        // 3. Queue it: portraits are screen-space images the renderer presents over the scene.
        if let Some(iq) = world.resource_mut::<UiImageQueue>() {
            for image in images {
                iq.push(image);
            }
        }
        if let Some(tq) = world.resource_mut::<TextQueue>() {
            for text in texts {
                tq.push(text);
            }
        }
    }

    fn name(&self) -> &'static str {
        "dialogue_system"
    }
}
