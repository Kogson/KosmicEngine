// SPDX-License-Identifier: GPL-3.0-only

//! What the page looks like.

use std::ops::RangeInclusive;

use cosmic::{
    Element,
    iced::{
        Alignment, Length,
        core::text::{Ellipsize, EllipsizeHeightLimit},
    },
    widget,
};
use kosmicengine::{Fit, Graphics, Look, Making, Missing, Settings, Wallpaper, artist};

use crate::{KINDS, MINUTES, Message, Page, login_script, steam};

const MINUTE_NAMES: [&str; 7] = [
    "1 minute",
    "5 minutes",
    "15 minutes",
    "30 minutes",
    "1 hour",
    "2 hours",
    "4 hours",
];
const FITS: [Fit; 3] = [Fit::Fill, Fit::Whole, Fit::Stretch];
const FIT_NAMES: [&str; 3] = ["Fill the screen", "Show all of it", "Stretch"];
const DECODERS: [&str; 2] = ["Graphics card", "Processor"];
/// Two options fit next to each other from this width on
const WIDE: f32 = 640.0;
/// Wider than the longest label in fonts like DejaVu Serif, so what comes after them is in line
const LABEL: Length = Length::Fixed(104.0);
/// The same for all options, so the ones next to each other are in line
const ROW: Length = Length::Fixed(30.0);
/// How wide a wallpaper from Steam is, and how high its picture
const TILE: Length = Length::Fixed(144.0);

impl Page {
    pub fn view(&self) -> Element<'_, Message> {
        if let Some(search) = &self.search {
            return self.steam_page(search);
        }
        let space = cosmic::theme::spacing();
        widget::responsive(move |size| {
            let wide = size.width >= WIDE;
            let chosen = self.chosen();
            let version =
                widget::text::caption(concat!("KosmicEngine ", env!("CARGO_PKG_VERSION")));
            let page = widget::column::with_capacity(7)
                .push_maybe((self.problem.as_ref()).map(|text| widget::warning(text.as_str())))
                .push(card(rows(vec![self.change(wide), self.login_screen()])))
                .push(card(self.wallpapers(chosen)))
                .push_maybe(
                    (chosen.filter(|chosen| chosen.is_scene()))
                        .and_then(|_| self.lacks())
                        .map(card),
                )
                .push_maybe(chosen.and_then(|chosen| self.improve(chosen)).map(card))
                .push_maybe(chosen.map(|chosen| card(look(chosen, wide))))
                .push(card(graphics(self.settings.graphics, wide)))
                .push(widget::container(version).center_x(Length::Fill))
                .spacing(space.space_xxs);
            // inside, so the scrollbar is next to the options and not on top of them
            widget::scrollable(widget::container(page).padding([0, space.space_m]))
                .height(Length::Fill)
                .into()
        })
        .into()
    }

    /// What Steam downloaded for Wallpaper Engine
    fn steam_page(&self, search: &str) -> Element<'_, Message> {
        let space = cosmic::theme::spacing();
        let back = widget::button::text("Back")
            .leading_icon(widget::icon::from_name("go-previous-symbolic"))
            .on_press(Message::Steam(None));
        let mut field = widget::search_input("Search", search.to_owned())
            .on_input(|text| Message::Steam(Some(text)))
            .width(Length::Fixed(200.0));
        if !search.is_empty() {
            field = field.on_clear(Message::Steam(Some(String::new())));
        }
        let title = widget::row::with_capacity(2)
            .push(back)
            .push(widget::text::heading("From Steam"))
            .align_y(Alignment::Center)
            .spacing(space.space_xxs);
        let kinds = (self.has_both_kinds())
            .then(|| widget::dropdown(&KINDS[..], Some(self.kind), Message::Kind));
        let find = widget::row::with_capacity(2)
            .push_maybe(kinds)
            .push(field)
            .align_y(Alignment::Center)
            .spacing(space.space_xxs);
        // In a narrow window these two get a line of their own.
        let head = widget::flex_row(vec![title.into(), find.into()])
            .align_items(Alignment::Center)
            .justify_content(widget::JustifyContent::SPACE_BETWEEN)
            .width(Length::Fill);
        let tiles: Vec<_> = self.named(search).map(|item| self.tile(item)).collect();
        let tiles: Element<_> = if !tiles.is_empty() {
            widget::flex_row(tiles)
                .row_spacing(space.space_s)
                .column_spacing(space.space_xxs)
                .width(Length::Fill)
                .into()
        } else if self.steam.items.is_empty() {
            widget::text::body("Steam has no wallpapers for Wallpaper Engine on this PC yet").into()
        } else {
            widget::text::body("None of them has this name").into()
        };
        let more =
            widget::button::text("Find more in the Steam Workshop").on_press(Message::Workshop);
        let end = widget::column::with_capacity(2)
            .push_maybe(cant_be_shown(self.steam.webs).map(widget::text::caption))
            .push(more)
            .align_x(Alignment::Center)
            .width(Length::Fill);
        let scenes = self.steam.items.iter().any(|item| item.scene);
        let page = widget::column::with_capacity(3)
            .push_maybe(scenes.then(|| self.lacks()).flatten().map(card))
            .push(card(tiles))
            .push(end)
            .spacing(space.space_xxs);
        let around = |what| widget::container::<Message, _, _>(what).padding([0, space.space_m]);
        widget::column::with_capacity(3)
            .push_maybe(
                (self.problem.as_ref()).map(|text| around(widget::warning(text.as_str()).into())),
            )
            .push(around(card(head.into())))
            .push(widget::scrollable(around(page.into())).height(Length::Fill))
            .spacing(space.space_xxs)
            .into()
    }

    /// What no scene can be shown without, and how to get it
    fn lacks(&self) -> Option<Element<'_, Message>> {
        let missing = self.missing?;
        let (about, button) = match missing {
            Missing::Player if self.getting => (true, Some(("Getting it…", None))),
            Missing::Player => (true, Some(("Get it", Some(Message::GetPlayer)))),
            _ => (false, None),
        };
        let about = about.then(|| {
            widget::text::caption("A free program by waywallen. 55 MB to download, 40 MB stay")
        });
        let label = widget::column::with_capacity(2)
            .push(widget::text::body(missing.to_string()))
            .push_maybe(about)
            .width(Length::Fill);
        let button =
            button.map(|(does, press)| widget::button::standard(does).on_press_maybe(press));
        let row = widget::row::with_capacity(2)
            .push(label)
            .push_maybe(button)
            .align_y(Alignment::Center);
        Some(row.into())
    }

    fn tile(&self, item: &steam::Item) -> Element<'_, Message> {
        let picture: Element<_> = match self.previews.get(&item.id) {
            Some(Some(picture)) => widget::image(picture)
                .border_radius([9.0; 4])
                .width(TILE)
                .height(TILE)
                .into(),
            _ => widget::container(widget::icon::from_name("video-x-generic-symbolic").size(32))
                .center(TILE)
                .into(),
        };
        let name = widget::text::body(item.name.clone())
            .ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(2)))
            .align_x(Alignment::Center)
            .width(TILE)
            .height(Length::Fixed(40.0)); // two lines
        let kind = if item.scene { "Scene" } else { "Video" };
        let (does, press) = if self.is_added(item) {
            ("Added", None)
        } else if self.waits(item) {
            ("Adding…", None)
        } else {
            let add = || Message::AddFromSteam(item.clone());
            ("Add", self.can_add(item).then(add))
        };
        widget::column::with_capacity(4)
            .push(picture)
            .push(name)
            .push(widget::text::caption(kind))
            .push(
                widget::button::standard(does)
                    .name(format!("{does} {}", item.name))
                    .on_press_maybe(press),
            )
            .align_x(Alignment::Center)
            .spacing(cosmic::theme::spacing().space_xxs)
            .into()
    }

    /// The login screen belongs to the system, so this asks for the password.
    fn login_screen(&self) -> Element<'_, Message> {
        let on = self.login.unwrap_or_default();
        let can = self
            .login
            .filter(|_| login_script(&kosmicengine::program()).exists());
        let label = widget::column::with_capacity(2)
            .push(widget::text::body("Play on the login screen"))
            .push(widget::text::caption("It may slow down booting a bit"))
            .width(Length::Fill);
        let switch = widget::toggler(on).on_toggle_maybe(can.map(|_| Message::Login));
        hint(
            widget::row::with_capacity(2)
                .push(label)
                .push(switch)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            "The login box comes when the wallpaper is there. This asks for your password",
        )
    }

    fn change(&self, wide: bool) -> Element<'_, Message> {
        let Settings {
            on,
            minutes,
            shuffle,
            ..
        } = &self.settings;
        let shown = self.settings.shown();
        let others = shown.is_some_and(|shown| self.settings.after(&shown.id).is_some());
        let next = widget::button::text("Next now")
            .on_press_maybe((*on && others).then_some(Message::Next));
        rows(vec![
            beside(
                vec![
                    hint(
                        option("Wallpapers", widget::toggler(*on).on_toggle(Message::On)),
                        "Switched off, your own wallpaper comes back",
                    ),
                    option(
                        "Change every",
                        widget::dropdown(
                            &MINUTE_NAMES[..],
                            MINUTES.iter().position(|minute| minute == minutes),
                            Message::Every,
                        ),
                    ),
                ],
                wide,
            ),
            beside(
                vec![
                    hint(
                        option(
                            "Shuffle",
                            widget::toggler(*shuffle).on_toggle(Message::Shuffle),
                        ),
                        "In random order. All of them come before one comes again",
                    ),
                    in_line(next).align_right(Length::Fill).into(),
                ],
                wide,
            ),
        ])
    }

    /// In the place of the trash can. "Keep" is where that was, so a double click deletes nothing.
    fn question(&self) -> Option<Element<'_, Message>> {
        let yes = self.asking.clone()?;
        let (what, id) = match &yes {
            Message::Remove(id) => ("", id),
            Message::RemoveCopy(id) => ("the improved copy of ", id),
            _ => return None,
        };
        let text = format!("Delete {what}{}?", self.wallpaper(id)?.name);
        let answers = widget::row::with_capacity(2)
            .push(widget::button::destructive("Delete").on_press(yes))
            .push(widget::button::standard("Keep").on_press(Message::Ask(None)))
            .spacing(cosmic::theme::spacing().space_xxs);
        Some(line(text, answers))
    }

    /// The AI makes a copy of the chosen one that is smoother and loops. Without the AI, there is only what it made before.
    fn improve(&self, chosen: &Wallpaper) -> Option<Element<'_, Message>> {
        if let Some(Message::RemoveCopy(_)) = &self.asking {
            return self.question();
        }
        let copies = !chosen.copies().is_empty();
        if !chosen.moving || chosen.is_scene() || !copies && !artist().exists() {
            return None;
        }
        let making = self.settings.making.as_ref();
        // Until it says something itself, it is still starting.
        let works = making.filter(|making| making.process == 0 || making.goes_on());
        let ours = making.filter(|making| making.id == chosen.id);
        if let Some(making) = ours.filter(|_| works.is_some()) {
            let stop = widget::button::text("Stop").on_press(Message::StopImproving);
            let bar = widget::determinate_linear(making.done).width(Length::Fill);
            return Some(hint(
                rows(vec![line(progress(making), stop), bar.into()]),
                "You can close this window. It waits while something is fullscreen",
            ));
        }
        let label = widget::column::with_capacity(2)
            .push(widget::text::body("AI improve"))
            .push(widget::text::caption(state(chosen, ours)))
            .width(Length::Fill);
        let mut row = vec![label.into()];
        if artist().exists() && !chosen.improved().exists() {
            let failed = ours.is_some_and(|making| making.problem.is_some());
            let button = widget::button::text(if failed { "Try again" } else { "Improve" });
            let free = works.is_none() && !self.stopping;
            let start = free.then(|| Message::Improve(chosen.id.clone()));
            row.push(hint(
                button.on_press_maybe(start),
                "An AI on this PC draws the frames in between, as many as your screen can show, and a way from the end to the start. That takes minutes to hours, but only once",
            ));
        }
        if copies {
            let on = widget::toggler(chosen.is_copy()).on_toggle(Message::Play);
            row.push(hint(on, "Switched off, the original is back"));
            let remove = widget::button::icon(widget::icon::from_name("edit-delete-symbolic"))
                .on_press(ask(Message::RemoveCopy(chosen.id.clone())));
            row.push(hint(remove, "Delete the copy. The original stays"));
        }
        let row = widget::row::with_children(row)
            .align_y(Alignment::Center)
            .spacing(cosmic::theme::spacing().space_xxs);
        Some(row.into())
    }

    /// All of them as pictures. The options below belong to the chosen one.
    fn wallpapers(&self, chosen: Option<&Wallpaper>) -> Element<'_, Message> {
        let space = cosmic::theme::spacing();
        let list = &self.settings.list;
        let name = match (self.adding.len(), chosen) {
            (0, None) if list.is_empty() => "Add videos, gifs and pictures".into(),
            (0, None) => "No wallpaper is enabled".into(),
            (0, Some(chosen)) if chosen.disabled => format!("{} (switched off)", chosen.name),
            (0, Some(chosen)) => chosen.name.clone(),
            (1, _) => "Adding a wallpaper…".into(),
            (count, _) => format!("Adding {count} wallpapers…"),
        };
        let add = widget::button::icon(widget::icon::from_name("list-add-symbolic"))
            .on_press_maybe(self.adding.is_empty().then_some(Message::Add));
        let remove = chosen.map(|chosen| {
            let remove = widget::button::icon(widget::icon::from_name("edit-delete-symbolic"))
                .on_press(ask(Message::Remove(chosen.id.clone())));
            hint(remove, "Remove this wallpaper")
        });
        let steam = (self.steam != steam::Found::default()).then(|| {
            let open = Message::Steam(Some(String::new()));
            hint(
                widget::button::text("From Steam").on_press(open),
                "What you have for Wallpaper Engine in Steam",
            )
        });
        let head: Element<_> = widget::row::with_capacity(4)
            .push(widget::text::heading(name).width(Length::Fill))
            .push_maybe(steam)
            .push(hint(add, "Add wallpapers"))
            .push_maybe(remove)
            .align_y(Alignment::Center)
            .spacing(space.space_xxs)
            .into();
        let question = self.question();
        let head = match self.asking {
            Some(Message::Remove(_)) => question.unwrap_or(head),
            _ => head,
        };
        if list.is_empty() {
            return head;
        }
        let pictures = list.iter().map(|wallpaper| {
            let small = kosmicengine::folder().join(&wallpaper.id).join("small.jpg");
            let (width, height) = (Length::Fixed(112.0), Length::Fixed(63.0));
            let id = wallpaper.id.clone();
            let (opacity, press) = if wallpaper.disabled {
                (0.3, Message::Edit(id.clone()))
            } else {
                (1.0, Message::Show(id.clone()))
            };
            let picture = widget::image(small)
                .border_radius([9.0; 4])
                .opacity(opacity)
                .width(width)
                .height(height);
            // `button::image` can't make its picture paler.
            let picture = widget::button::custom_image_button(picture, None)
                .name(wallpaper.name.as_str())
                .padding(0)
                .class(cosmic::theme::Button::Image)
                .selected(chosen.is_some_and(|chosen| chosen.id == wallpaper.id))
                .on_press(press);
            let enabled = widget::toggler(!wallpaper.disabled)
                .on_toggle(move |on| Message::Enable(id.clone(), on));
            let both = widget::column::with_capacity(2)
                .push(picture)
                .push(hint(
                    enabled,
                    "Enabled. Switched off, it stays here but is never shown",
                ))
                .align_x(Alignment::Center)
                .spacing(space.space_xxs);
            (wallpaper.id.clone(), both.into())
        });
        let pictures = widget::reorderable_flex_row(Message::Order)
            .extend(pictures)
            .spacing(space.space_xxs)
            .width(Length::Fill);
        rows(vec![head, pictures.into()])
    }
}

fn cant_be_shown(webs: usize) -> Option<String> {
    match webs {
        0 => None,
        1 => Some("1 web wallpaper can't be shown".into()),
        _ => Some(format!("{webs} web wallpapers can't be shown")),
    }
}

/// The options of one wallpaper
fn look(wallpaper: &Wallpaper, wide: bool) -> Element<'_, Message> {
    let look = wallpaper.look;
    let slide = |label, range, value, change: fn(&mut Look, f32)| {
        slider(label, range, value, percent(value), set(look, change))
    };
    let toggle = |label, on, change: fn(&mut Look, bool)| {
        option(label, widget::toggler(on).on_toggle(set(look, change)))
    };
    let mut picture = vec![
        option(
            "Fit",
            widget::dropdown(
                &FIT_NAMES[..],
                FITS.iter().position(|fit| *fit == look.fit),
                set(look, |l, fit| l.fit = FITS[fit]),
            ),
        ),
        slide("Zoom", Look::ZOOM, look.zoom, |l, v| l.zoom = v),
        slide("Position X", Look::PART, look.x, |l, v| l.x = v),
        slide("Position Y", Look::PART, look.y, |l, v| l.y = v),
    ];
    if wallpaper.moving {
        picture.push(slide("Speed", Look::SPEED, look.speed, |l, v| l.speed = v));
    }
    // What goes around has nothing to fade, and a scene never starts again.
    if wallpaper.moving && !wallpaper.is_around() && !wallpaper.is_scene() {
        picture.push(hint(
            slider(
                "Loop fade",
                Look::LOOP_FADE,
                look.loop_fade,
                match look.loop_fade {
                    0.0 => "Off".into(),
                    seconds => format!("{seconds:.1} s"),
                },
                set(look, |l, v| l.loop_fade = v),
            ),
            "Fades the end into the start. After a moment that is saved in a copy, which is lighter to play. Off is best for videos that loop by themselves",
        ));
    }
    picture.push(toggle("Mirror", look.mirror, |l, on| l.mirror = on));
    let color = vec![
        slide("Brightness", Look::COLOR, look.brightness, |l, v| {
            l.brightness = v
        }),
        slide("Contrast", Look::COLOR, look.contrast, |l, v| {
            l.contrast = v
        }),
        hint(
            slide("Gamma", Look::GAMMA, look.gamma, |l, v| l.gamma = v),
            "Lifts dark parts without making bright ones brighter",
        ),
        slide("Saturation", Look::COLOR, look.saturation, |l, v| {
            l.saturation = v
        }),
        slider(
            "Hue",
            Look::PART,
            look.hue,
            format!("{:.0}°", look.hue * 360.0),
            set(look, |l, v| l.hue = v),
        ),
        slide("Warmth", Look::WARMTH, look.warmth, |l, v| l.warmth = v),
    ];
    let soft = vec![
        slide("Blur", Look::PART, look.blur, |l, v| l.blur = v),
        slide("Sharpness", Look::PART, look.sharpness, |l, v| {
            l.sharpness = v
        }),
    ];
    let film = vec![
        hint(
            slide("Vignette", Look::PART, look.vignette, |l, v| l.vignette = v),
            "Darker towards the corners",
        ),
        slide("Grain", Look::PART, look.grain, |l, v| l.grain = v),
    ];
    let buttons = widget::row::with_capacity(2)
        .push(hint(
            widget::button::text("Use for all").on_press(Message::LookForAll),
            "Gives all wallpapers these options",
        ))
        .push(
            widget::button::text("Reset").on_press(Message::Look(Look::default().for_video(&look))),
        );
    rows(vec![
        beside(vec![group("Picture", picture), group("Color", color)], wide),
        beside(vec![group("Effects", soft), group("Film", film)], wide),
        beside(
            vec![
                hint(
                    toggle("Pixelated", look.pixelated, |l, on| l.pixelated = on),
                    "Hard edges between the pixels, for pixel art",
                ),
                in_line(buttons).align_right(Length::Fill).into(),
            ],
            wide,
        ),
    ])
}

/// The options that count for all wallpapers
fn graphics(graphics: Graphics, wide: bool) -> Element<'static, Message> {
    let toggle = |label, on, change: fn(&mut Graphics, bool)| {
        option(label, widget::toggler(on).on_toggle(set(graphics, change)))
    };
    let limit = match graphics.fps {
        Graphics::MOST_FPS.. => "None".into(),
        fps => format!("{fps} fps"),
    };
    let fps = *Graphics::FPS.start() as f32..=*Graphics::FPS.end() as f32;
    let less = vec![
        hint(
            slider(
                "Frame limit",
                fps,
                graphics.fps as f32,
                limit,
                set(graphics, |g, fps: f32| g.fps = fps.round() as u32),
            ),
            "How many pictures a wallpaper may show in a second",
        ),
        hint(
            slider(
                "Resolution",
                Graphics::RESOLUTION,
                graphics.resolution,
                percent(graphics.resolution),
                set(graphics, |g, v| g.resolution = v),
            ),
            "100 % is as sharp as your screen, less is less work",
        ),
    ];
    let more = vec![
        hint(
            slider(
                "Change fade",
                Graphics::FADE,
                graphics.fade,
                format!("{:.1} s", graphics.fade),
                set(graphics, |g, v| g.fade = v),
            ),
            "Fades one wallpaper into the next. How a video starts again is the loop fade in its own options",
        ),
        hint(
            option(
                "Decode with",
                widget::dropdown(
                    &DECODERS[..],
                    Some(usize::from(graphics.processor)),
                    set(graphics, |g, with| g.processor = with == 1),
                ),
            ),
            "Try the processor if videos flicker or stay black",
        ),
    ];
    rows(vec![
        beside(
            vec![
                group("For all wallpapers", more),
                group("Performance", less),
            ],
            wide,
        ),
        beside(
            vec![
                in_line(widget::text::heading("Pause for"))
                    .width(LABEL)
                    .into(),
                hint(
                    toggle("Fullscreen", graphics.pause_fullscreen, |g, on| {
                        g.pause_fullscreen = on
                    }),
                    "While a game or a film fills the screen",
                ),
                hint(
                    toggle("Maximized", graphics.pause_maximized, |g, on| {
                        g.pause_maximized = on
                    }),
                    "While you use a maximized window",
                ),
                hint(
                    toggle("Battery", graphics.pause_battery, |g, on| {
                        g.pause_battery = on
                    }),
                    "While a laptop is not plugged in",
                ),
            ],
            wide,
        ),
    ])
}

/// Turns options into the message that saves them.
trait Options: Copy + 'static {
    fn message(self) -> Message;
}

impl Options for Look {
    fn message(self) -> Message {
        Message::Look(self)
    }
}

impl Options for Graphics {
    fn message(self) -> Message {
        Message::Graphics(self)
    }
}

/// A message with these options and one change
fn set<O: Options + Send + Sync, T: 'static>(
    options: O,
    change: fn(&mut O, T),
) -> impl Fn(T) -> Message + Send + Sync + 'static {
    move |value| {
        let mut options = options;
        change(&mut options, value);
        options.message()
    }
}

fn percent(value: f32) -> String {
    format!("{:.0} %", value * 100.0)
}

/// Next to each other, or below each other in a narrow window
fn beside(items: Vec<Element<'_, Message>>, wide: bool) -> Element<'_, Message> {
    if wide {
        widget::row::with_children(items)
            .spacing(cosmic::theme::spacing().space_m)
            .into()
    } else {
        rows(items)
    }
}

/// What the AI does right now
fn progress(making: &Making) -> String {
    let what = making.frames.map(kosmicengine::frames);
    let what = what.unwrap_or_else(|| "Looking at the video".into());
    match making.left {
        None => what,
        Some(minutes @ 0..=90) => format!("{what}, {} min left", minutes.max(1)),
        Some(minutes) => format!("{what}, {:.1} h left", minutes as f32 / 60.0),
    }
}

/// What the AI could make of it, what it made, or why it did not. `last`: how it ended, if this one was the last one.
fn state(chosen: &Wallpaper, last: Option<&Making>) -> String {
    if let Some(problem) = last.and_then(|last| last.problem.as_ref()) {
        return format!("It did not work: {problem}");
    }
    if let Some(note) = last.and_then(|last| last.note.clone()) {
        return note;
    }
    let made = chosen.improvement();
    match (chosen.improved().exists(), chosen.copies().is_empty()) {
        (true, _) => made,
        (_, true) => "More frames a second, and no jump where it starts again".into(),
        _ if made.is_empty() => "An older copy".into(),
        _ => format!("An older copy: {made}"),
    }
}

fn rows(items: Vec<Element<'_, Message>>) -> Element<'_, Message> {
    widget::column::with_children(items)
        .spacing(cosmic::theme::spacing().space_xxs)
        .into()
}

fn group<'a>(name: &'static str, mut options: Vec<Element<'a, Message>>) -> Element<'a, Message> {
    options.insert(0, widget::text::heading(name).into());
    widget::column::with_children(options)
        .width(Length::Fill)
        .into()
}

/// Around options that belong to the same thing
fn card(options: Element<'_, Message>) -> Element<'_, Message> {
    let space = cosmic::theme::spacing();
    widget::container(options)
        .class(cosmic::theme::Container::List)
        .padding([space.space_xxs, space.space_s])
        .width(Length::Fill)
        .into()
}

fn ask(what: Message) -> Message {
    Message::Ask(Some(Box::new(what)))
}

/// As high as an option
fn in_line<'a>(
    what: impl Into<Element<'a, Message>>,
) -> widget::Container<'a, Message, cosmic::Theme> {
    widget::container(what).center_y(ROW)
}

/// A text that can be long, and what to do about it
fn line<'a>(text: String, button: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    widget::row::with_capacity(2)
        .push(widget::text::body(text).width(Length::Fill))
        .push(button)
        .align_y(Alignment::Center)
        .into()
}

fn hint<'a>(what: impl Into<Element<'a, Message>>, text: &'static str) -> Element<'a, Message> {
    let text = widget::text::body(text);
    widget::tooltip(what, text, widget::tooltip::Position::Top).into()
}

fn option<'a>(
    label: &'static str,
    control: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    widget::row::with_capacity(2)
        .push(widget::text::body(label).width(Length::Fill))
        .push(control)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .height(ROW)
        .into()
}

fn slider<'a>(
    label: &'static str,
    range: RangeInclusive<f32>,
    value: f32,
    text: String,
    change: impl Fn(f32) -> Message + 'static,
) -> Element<'a, Message> {
    widget::row::with_capacity(3)
        .push(widget::text::body(label).width(LABEL))
        .push(widget::slider(range, value, change).step(0.01))
        .push(
            widget::text::body(text)
                .align_x(Alignment::End)
                .width(Length::Fixed(64.0)),
        )
        .align_y(Alignment::Center)
        .spacing(cosmic::theme::spacing().space_xxs)
        .width(Length::Fill)
        .height(ROW)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn says_what_cant_be_shown() {
        assert_eq!(cant_be_shown(0), None);
        assert_eq!(cant_be_shown(1).unwrap(), "1 web wallpaper can't be shown");
        assert_eq!(cant_be_shown(2).unwrap(), "2 web wallpapers can't be shown");
    }

    #[test]
    fn the_row_says_what_the_ai_does() {
        let mut making = Making::default();
        assert_eq!(progress(&making), "Looking at the video");
        making.frames = Some((23.976, 180.0));
        assert_eq!(progress(&making), "24 → 180 frames a second");
        for (left, text) in [(0, "1 min"), (3, "3 min"), (90, "90 min"), (150, "2.5 h")] {
            making.left = Some(left);
            let all = format!("24 → 180 frames a second, {text} left");
            assert_eq!(progress(&making), all);
        }
    }

    #[test]
    fn the_row_says_what_became_of_it() {
        let folder = std::env::temp_dir().join(format!("kosmicengine-row-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let mut chosen = Wallpaper {
            file: folder.join("wallpaper.mp4").to_str().unwrap().into(),
            ..Wallpaper::default()
        };
        let none = "More frames a second, and no jump where it starts again";
        assert_eq!(state(&chosen, None), none);
        let mut last = Making {
            note: Some("Nothing to improve: 180 frames a second, and it loops".into()),
            ..Making::default()
        };
        assert_eq!(state(&chosen, Some(&last)), last.note.clone().unwrap());
        last = Making {
            problem: Some("The disk is almost full".into()),
            ..Making::default()
        };
        let problem = "It did not work: The disk is almost full";
        assert_eq!(state(&chosen, Some(&last)), problem);

        // Made by an older version
        fs::write(folder.join("wallpaper-around.mp4"), "").unwrap();
        assert_eq!(state(&chosen, None), "An older copy");
        chosen.frames = Some((24.0, 180.0));
        let older = "An older copy: 24 → 180 frames a second";
        assert_eq!(state(&chosen, None), older);
        assert_eq!(state(&chosen, Some(&last)), problem);

        fs::write(chosen.improved(), "").unwrap();
        chosen.looped = "Loop created".into();
        let improved = "24 → 180 frames a second · Loop created";
        assert_eq!(state(&chosen, None), improved);
        fs::remove_dir_all(folder).unwrap();
    }
}
