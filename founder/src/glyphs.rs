//! Found'er draws Lunicons where macOS would draw SF Symbols.
//!
//! Symbols with no fitting Lunicon stay SF Symbols; they are listed in `KEPT`.

/// The Lunicon drawn for SF Symbol `name`, if any.
pub(crate) fn lunicon(name: &str) -> Option<&'static str> {
    Some(match name {
        "chevron.down" => include_str!("../assets/glyphs/outline/chevron-down.svg"),
        "chevron.up" => include_str!("../assets/glyphs/outline/chevron-up.svg"),
        "chevron.left" => include_str!("../assets/glyphs/outline/chevron-left.svg"),
        "chevron.right" => include_str!("../assets/glyphs/outline/chevron-right.svg"),
        "chevron.up.chevron.down" => include_str!("../assets/glyphs/outline/chevron-up-down.svg"),
        "chevron.left.forwardslash.chevron.right" => include_str!("../assets/glyphs/outline/code.svg"),
        "circle.slash" => include_str!("../assets/glyphs/outline/ban.svg"),
        "circlebadge.2" => include_str!("../assets/glyphs/outline/tags.svg"),
        "clock" => include_str!("../assets/glyphs/outline/clock.svg"),
        "clock.arrow.circlepath" => include_str!("../assets/glyphs/outline/history.svg"),
        "display" => include_str!("../assets/glyphs/outline/monitor-2.svg"),
        "doc" => include_str!("../assets/glyphs/outline/file.svg"),
        "doc.fill" => include_str!("../assets/glyphs/solid/file.svg"),
        "doc.richtext" => include_str!("../assets/glyphs/outline/file-text.svg"),
        "doc.richtext.fill" => include_str!("../assets/glyphs/solid/file-text-2.svg"),
        "doc.text.fill" => include_str!("../assets/glyphs/solid/file-text.svg"),
        "ellipsis" => include_str!("../assets/glyphs/outline/more-horizontal.svg"),
        "ellipsis.circle" => include_str!("../assets/glyphs/outline/more-horizontal-circle.svg"),
        "eject" => include_str!("../assets/glyphs/outline/eject.svg"),
        "eject.fill" => include_str!("../assets/glyphs/solid/eject.svg"),
        "externaldrive" => include_str!("../assets/glyphs/outline/hard-drive.svg"),
        "externaldrive.fill" => include_str!("../assets/glyphs/solid/hard-drive.svg"),
        "externaldrive.badge.icloud" => include_str!("../assets/glyphs/outline/cloud-2.svg"),
        "internaldrive" => include_str!("../assets/glyphs/outline/hard-drive.svg"),
        "internaldrive.fill" => include_str!("../assets/glyphs/solid/hard-drive.svg"),
        "eye" => include_str!("../assets/glyphs/outline/eye.svg"),
        "film" => include_str!("../assets/glyphs/outline/film.svg"),
        "film.fill" => include_str!("../assets/glyphs/solid/film.svg"),
        "folder" => include_str!("../assets/glyphs/outline/folder.svg"),
        "folder.fill" => include_str!("../assets/glyphs/solid/folder.svg"),
        "folder.badge.gearshape" => include_str!("../assets/glyphs/outline/folder-sparkle.svg"),
        "folder.badge.plus" => include_str!("../assets/glyphs/outline/folder-plus.svg"),
        "gearshape" => include_str!("../assets/glyphs/outline/settings.svg"),
        "gearshape.2" => include_str!("../assets/glyphs/outline/settings-3.svg"),
        "globe" => include_str!("../assets/glyphs/outline/globe.svg"),
        "hammer" => include_str!("../assets/glyphs/outline/hammer.svg"),
        "house" => include_str!("../assets/glyphs/outline/home.svg"),
        "icloud" => include_str!("../assets/glyphs/outline/cloud.svg"),
        "info" => include_str!("../assets/glyphs/outline/info.svg"),
        "list.bullet" => include_str!("../assets/glyphs/outline/list.svg"),
        "list.bullet.indent" => include_str!("../assets/glyphs/outline/indent.svg"),
        "lock.fill" => include_str!("../assets/glyphs/solid/lock.svg"),
        "menubar.dock.rectangle" => include_str!("../assets/glyphs/outline/monitor.svg"),
        "minus" => include_str!("../assets/glyphs/outline/minus.svg"),
        "plus" => include_str!("../assets/glyphs/outline/plus.svg"),
        "network" => include_str!("../assets/glyphs/outline/network.svg"),
        "opticaldisc" => include_str!("../assets/glyphs/outline/disc.svg"),
        "pause.circle.fill" => include_str!("../assets/glyphs/solid/pause-circle.svg"),
        "play.circle.fill" => include_str!("../assets/glyphs/solid/play-circle.svg"),
        "pc" => include_str!("../assets/glyphs/outline/monitor-2.svg"),
        "pencil.tip.crop.circle" => include_str!("../assets/glyphs/outline/pen-circle.svg"),
        "person.2" => include_str!("../assets/glyphs/outline/users.svg"),
        "person.badge.plus" => include_str!("../assets/glyphs/outline/user-plus.svg"),
        "person.crop.circle" => include_str!("../assets/glyphs/outline/user-circle.svg"),
        "person.and.background.dotted" => include_str!("../assets/glyphs/outline/user-focus.svg"),
        "photo" => include_str!("../assets/glyphs/outline/image.svg"),
        "photo.fill" => include_str!("../assets/glyphs/solid/image.svg"),
        "photo.on.rectangle.angled" => include_str!("../assets/glyphs/outline/images.svg"),
        "questionmark.square" => include_str!("../assets/glyphs/outline/help-square.svg"),
        "rectangle.connected.to.line.below" => include_str!("../assets/glyphs/outline/server-network.svg"),
        "rectangle.on.rectangle.fill" => include_str!("../assets/glyphs/solid/presentation.svg"),
        "rectangle.split.3x1" => include_str!("../assets/glyphs/outline/layout-columns.svg"),
        "rotate.left" => include_str!("../assets/glyphs/outline/rotate-ccw.svg"),
        "rotate.right" => include_str!("../assets/glyphs/outline/rotate-cw.svg"),
        "safari.fill" => include_str!("../assets/glyphs/solid/compass.svg"),
        "scissors" => include_str!("../assets/glyphs/outline/scissors.svg"),
        "server.rack" => include_str!("../assets/glyphs/outline/server.svg"),
        "shippingbox.fill" => include_str!("../assets/glyphs/solid/package.svg"),
        "sidebar.left" => include_str!("../assets/glyphs/outline/sidebar.svg"),
        "sidebar.right" => include_str!("../assets/glyphs/outline/sidebar-right.svg"),
        "square.and.arrow.up" => include_str!("../assets/glyphs/outline/share.svg"),
        "square.grid.2x2" => include_str!("../assets/glyphs/outline/layout-grid.svg"),
        "square.grid.3x3" => include_str!("../assets/glyphs/outline/grid-3x3.svg"),
        "squares.below.rectangle" => include_str!("../assets/glyphs/outline/carousel.svg"),
        "tablecells.fill" => include_str!("../assets/glyphs/solid/table.svg"),
        "tag" => include_str!("../assets/glyphs/outline/tag.svg"),
        "terminal" => include_str!("../assets/glyphs/outline/terminal.svg"),
        "trash" => include_str!("../assets/glyphs/outline/trash.svg"),
        "waveform" => include_str!("../assets/glyphs/outline/waveform.svg"),
        "wrench.and.screwdriver.fill" => include_str!("../assets/glyphs/solid/tools.svg"),
        "building.classical.columns" => include_str!("../assets/glyphs/outline/bank.svg"),
        "figure.walk.diamond" => include_str!("../assets/glyphs/outline/footsteps.svg"),
        "arrow.down.circle" => include_str!("../assets/glyphs/outline/arrow-down-circle.svg"),
        "appstore" => include_str!("../assets/glyphs/outline/apps.svg"),
        "music" => include_str!("../assets/glyphs/outline/music.svg"),
        "airdrop" => include_str!("../assets/glyphs/outline/podcast.svg"),
        "bonjour" => include_str!("../assets/glyphs/outline/live.svg"),
        "xmark.circle.fill" => include_str!("../assets/glyphs/solid/x-circle.svg"),
        "app.fill" => include_str!("../assets/glyphs/solid/window.svg"),
        "desktopcomputer" => include_str!("../assets/glyphs/outline/monitor.svg"),
        "macbook.gen1" => include_str!("../assets/glyphs/outline/laptop.svg"),
        "macbook.gen2" => include_str!("../assets/glyphs/outline/laptop-2.svg"),
        "macpro.gen3.server" => include_str!("../assets/glyphs/outline/server.svg"),
        "airport.extreme" => include_str!("../assets/glyphs/outline/router.svg"),
        "airport.extreme.tower" => include_str!("../assets/glyphs/outline/router-2.svg"),
        "person.fill" => include_str!("../assets/glyphs/solid/user.svg"),
        "person.2.fill" => include_str!("../assets/glyphs/solid/users.svg"),
        "figure.stand" => include_str!("../assets/glyphs/outline/accessibility.svg"),
        "figure.stand.dress" => include_str!("../assets/glyphs/outline/dress.svg"),
        "figure" => include_str!("../assets/glyphs/outline/user-2.svg"),
        "figure.child" => include_str!("../assets/glyphs/outline/baby.svg"),
        "face.smiling" => include_str!("../assets/glyphs/outline/emoji-smile.svg"),
        "brain" => include_str!("../assets/glyphs/outline/brain.svg"),
        "brain.head.profile.fill" => include_str!("../assets/glyphs/solid/brain-circuit.svg"),
        "eye.half.closed" => include_str!("../assets/glyphs/outline/eye-closed.svg"),
        "mouth.fill" => include_str!("../assets/glyphs/solid/lips.svg"),
        "lungs.fill" => include_str!("../assets/glyphs/solid/lungs.svg"),
        "hand.raised.fill" => include_str!("../assets/glyphs/solid/hand.svg"),
        "hand.thumbsup.fill" => include_str!("../assets/glyphs/solid/thumbs-up.svg"),
        "hand.thumbsdown.fill" => include_str!("../assets/glyphs/solid/thumbs-down.svg"),
        "hand.tap.fill" => include_str!("../assets/glyphs/solid/tap.svg"),
        "hand.rays.fill" => include_str!("../assets/glyphs/solid/hand-sparkle.svg"),
        "rectangle.and.hand.point.up.left.fill" => include_str!("../assets/glyphs/solid/button-click.svg"),
        "hand.point.right.fill" => include_str!("../assets/glyphs/solid/hand-point-right.svg"),
        "hand.point.up.fill" => include_str!("../assets/glyphs/solid/hand-point-up.svg"),
        "hand.wave.fill" => include_str!("../assets/glyphs/solid/hand-wave.svg"),
        "hare.fill" => include_str!("../assets/glyphs/solid/rabbit.svg"),
        "tortoise.fill" => include_str!("../assets/glyphs/solid/turtle.svg"),
        "dog.fill" => include_str!("../assets/glyphs/solid/dog.svg"),
        "cat.fill" => include_str!("../assets/glyphs/solid/cat.svg"),
        "bird.fill" => include_str!("../assets/glyphs/solid/bird.svg"),
        "ant.fill" => include_str!("../assets/glyphs/solid/bug-2.svg"),
        "ladybug.fill" => include_str!("../assets/glyphs/solid/ladybug.svg"),
        "fish.fill" => include_str!("../assets/glyphs/solid/fish.svg"),
        "pawprint.fill" => include_str!("../assets/glyphs/solid/paw.svg"),
        "leaf.fill" => include_str!("../assets/glyphs/solid/leaf.svg"),
        "globe.americas.fill" => include_str!("../assets/glyphs/solid/globe.svg"),
        "globe.europe.africa.fill" => include_str!("../assets/glyphs/solid/globe-2.svg"),
        "globe.asia.australia.fill" => include_str!("../assets/glyphs/solid/desk-globe.svg"),
        "globe.central.south.asia.fill" => include_str!("../assets/glyphs/solid/earth-eco.svg"),
        "sun.max.fill" => include_str!("../assets/glyphs/solid/sun.svg"),
        "sunrise.fill" => include_str!("../assets/glyphs/solid/sunrise.svg"),
        "sunset.fill" => include_str!("../assets/glyphs/solid/sunset.svg"),
        "sun.horizon.fill" => include_str!("../assets/glyphs/solid/sun-horizon.svg"),
        "moon.fill" => include_str!("../assets/glyphs/solid/moon.svg"),
        "sparkles" => include_str!("../assets/glyphs/outline/sparkles.svg"),
        "moon.stars.fill" => include_str!("../assets/glyphs/solid/moon-star.svg"),
        "cloud.fill" => include_str!("../assets/glyphs/solid/cloud.svg"),
        "cloud.drizzle.fill" => include_str!("../assets/glyphs/solid/cloud-drizzle.svg"),
        "cloud.rain.fill" => include_str!("../assets/glyphs/solid/cloud-rain.svg"),
        "cloud.snow.fill" => include_str!("../assets/glyphs/solid/cloud-snow.svg"),
        "cloud.bolt.fill" => include_str!("../assets/glyphs/solid/cloud-lightning.svg"),
        "cloud.sun.fill" => include_str!("../assets/glyphs/solid/cloud-sun.svg"),
        "cloud.moon.fill" => include_str!("../assets/glyphs/solid/cloud-moon.svg"),
        "wind" => include_str!("../assets/glyphs/outline/wind.svg"),
        "snowflake" => include_str!("../assets/glyphs/outline/snowflake.svg"),
        "tornado" => include_str!("../assets/glyphs/outline/tornado.svg"),
        "hurricane" => include_str!("../assets/glyphs/outline/cyclone.svg"),
        "thermometer.medium" => include_str!("../assets/glyphs/outline/thermometer-half.svg"),
        "rainbow" => include_str!("../assets/glyphs/outline/rainbow.svg"),
        "drop.fill" => include_str!("../assets/glyphs/solid/droplet.svg"),
        "water.waves" => include_str!("../assets/glyphs/outline/waves.svg"),
        "flame.fill" => include_str!("../assets/glyphs/solid/fire.svg"),
        "mountain.2.fill" => include_str!("../assets/glyphs/solid/mountain.svg"),
        "tree.fill" => include_str!("../assets/glyphs/solid/tree.svg"),
        "camera.macro" => include_str!("../assets/glyphs/outline/flower.svg"),
        "allergens.fill" => include_str!("../assets/glyphs/solid/pollen.svg"),
        "fossil.shell.fill" => include_str!("../assets/glyphs/solid/seashell.svg"),
        "atom" => include_str!("../assets/glyphs/outline/atom.svg"),
        "fork.knife" => include_str!("../assets/glyphs/outline/utensils.svg"),
        "spoon.serving" => include_str!("../assets/glyphs/outline/ladle.svg"),
        "cup.and.saucer.fill" => include_str!("../assets/glyphs/solid/coffee.svg"),
        "cup.and.heat.waves.fill" => include_str!("../assets/glyphs/solid/tea.svg"),
        "mug.fill" => include_str!("../assets/glyphs/solid/mug.svg"),
        "takeoutbag.and.cup.and.straw.fill" => include_str!("../assets/glyphs/solid/soft-drink.svg"),
        "wineglass.fill" => include_str!("../assets/glyphs/solid/wine-glass.svg"),
        "waterbottle.fill" => include_str!("../assets/glyphs/solid/water-bottle.svg"),
        "apple.slice.fill" => include_str!("../assets/glyphs/solid/apple.svg"),
        "carrot.fill" => include_str!("../assets/glyphs/solid/carrot.svg"),
        "frying.pan.fill" => include_str!("../assets/glyphs/solid/frying-pan.svg"),
        "popcorn.fill" => include_str!("../assets/glyphs/solid/popcorn.svg"),
        "birthday.cake.fill" => include_str!("../assets/glyphs/solid/cake.svg"),
        "soccerball" => include_str!("../assets/glyphs/outline/soccer-ball.svg"),
        "baseball" => include_str!("../assets/glyphs/outline/baseball.svg"),
        "basketball.fill" => include_str!("../assets/glyphs/solid/basketball.svg"),
        "american.football.fill" => include_str!("../assets/glyphs/solid/american-football.svg"),
        "tennis.racket" => include_str!("../assets/glyphs/outline/tennis-racket.svg"),
        "hockey.puck.fill" => include_str!("../assets/glyphs/solid/hockey.svg"),
        "tennisball.fill" => include_str!("../assets/glyphs/solid/tennis-ball.svg"),
        "volleyball" => include_str!("../assets/glyphs/outline/volleyball.svg"),
        "sportscourt.fill" => include_str!("../assets/glyphs/solid/tennis-court.svg"),
        "skateboard.fill" => include_str!("../assets/glyphs/solid/skateboard.svg"),
        _ => return device(name),
    })
}

/// A network device's symbol comes from IconServices and names models we never listed.
fn device(name: &str) -> Option<&'static str> {
    let has = |part: &str| name.contains(part);
    Some(if has("laptop") || has("macbook") {
        include_str!("../assets/glyphs/outline/laptop.svg")
    } else if has("iphone") {
        include_str!("../assets/glyphs/outline/smartphone.svg")
    } else if has("ipad") {
        include_str!("../assets/glyphs/outline/tablet.svg")
    } else if has("appletv") || has("tv") {
        include_str!("../assets/glyphs/outline/tv.svg")
    } else if has("watch") {
        include_str!("../assets/glyphs/outline/watch.svg")
    } else if has("homepod") || has("hifispeaker") {
        include_str!("../assets/glyphs/outline/speaker.svg")
    } else if has("imac") || has("display") || has("desktopcomputer") {
        include_str!("../assets/glyphs/outline/monitor.svg")
    } else {
        return None;
    })
}

/// SF Symbols Found'er uses that Lunicons has nothing close to.
#[cfg(test)]
const KEPT: &[&str] = &[
    "circle",
    "circle.fill",
    "circlebadge",
    "circlebadge.fill",
    "macmini.gen2",
    "macstudio",
    "macpro.gen3",
    "figure.pregnant",
    "figure.arms.open",
    "figure.2.arms.open",
    "figure.2.and.child.holdinghands",
    "figure.and.child.holdinghands",
    "figure.2",
    "eyes",
    "eyebrow",
    "nose.fill",
    "mustache.fill",
    "ear.fill",
    "hearingdevice.ear.fill",
    "hand.raised.palm.facing.fill",
    "hand.raised.fingers.spread.fill",
    "hand.point.up.left.fill",
    "hand.point.left.fill",
    "hand.point.up.braille.fill",
    "hand.point.down.fill",
    "lizard.fill",
    "tropicalstorm",
    "american.football.professional.fill",
    "rugbyball.fill",
    "cricket.ball.fill",
    "athletic.track",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_lunicon_is_an_svg_on_the_24_grid() {
        for name in ["folder", "trash", "chevron.right", "dog.fill", "macbook.gen2", "iphone16"] {
            let svg = lunicon(name).unwrap_or_else(|| panic!("{name}"));
            assert!(svg.starts_with("<svg") && svg.contains("viewBox=\"0 0 24 24\""), "{name}");
        }
    }

    #[test]
    fn kept_symbols_stay_sf_symbols() {
        for name in KEPT {
            assert!(lunicon(name).is_none(), "{name}");
        }
    }
}

