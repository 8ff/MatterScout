//! The page owns one SVG sprite. Cards can repeat the same device without repeating IDs.

pub(super) fn art(kind: &str) -> &'static str {
    macro_rules! device {
        ($name:literal) => {
            concat!(
                r##"<svg class="product-art" viewBox="0 0 96 96" width="96" height="96" aria-hidden="true" focusable="false"><use href="#pa-"##,
                $name,
                r#""/></svg>"#
            )
        };
    }

    match kind {
        "remote" => device!("remote"),
        "power" => device!("control"),
        "plug" => device!("plug"),
        "motion" => device!("motion"),
        "climate" => device!("climate"),
        "contact" => device!("contact"),
        "gateway" => device!("gateway"),
        _ => device!("other"),
    }
}

pub(super) fn defs() -> &'static str {
    concat!(
        // A zero-size block avoids adding a line box. Hiding it also hides gradients in Chrome.
        r##"<svg width="0" height="0" display="block" aria-hidden="true" focusable="false"><defs>
<linearGradient id="pa-face" x2=".65" y2="1">
 <stop stop-color="#fff"/>
 <stop offset=".47" stop-color="#fafaf5"/>
 <stop offset="1" stop-color="#dedfd6"/>
</linearGradient>
<linearGradient id="pa-shell" x2="1" y2=".32">
 <stop stop-color="#e6e8de"/>
 <stop offset=".23" stop-color="#b6bdb3"/>
 <stop offset=".71" stop-color="#a7b1a7"/>
 <stop offset=".92" stop-color="#87958c"/>
 <stop offset="1" stop-color="#bcc3b7"/>
</linearGradient>
<linearGradient id="pa-edge" x2=".48" y2="1">
 <stop stop-color="#fff"/>
 <stop offset=".62" stop-color="#ebeee5"/>
 <stop offset="1" stop-color="#c4cabe"/>
</linearGradient>
<linearGradient id="pa-barrel" x2="0" y2="1">
 <stop stop-color="#fafbf5"/>
 <stop offset=".3" stop-color="#dce0d6"/>
 <stop offset=".76" stop-color="#bac3b9"/>
 <stop offset=".95" stop-color="#94a097"/>
 <stop offset="1" stop-color="#b1baae"/>
</linearGradient>
<linearGradient id="pa-recess" x2=".6" y2="1">
 <stop stop-color="#74827a"/>
 <stop offset=".45" stop-color="#b0b8ae"/>
 <stop offset="1" stop-color="#fff"/>
</linearGradient>
<linearGradient id="pa-steel" x2="0" y2="1">
 <stop stop-color="#85908a"/>
 <stop offset=".28" stop-color="#f8faf1"/>
 <stop offset=".57" stop-color="#b4bdb6"/>
 <stop offset=".91" stop-color="#62716d"/>
 <stop offset="1" stop-color="#8a9b93"/>
</linearGradient>
<linearGradient id="pa-glass" x2=".46" y2="1">
 <stop stop-color="#425d5b"/>
 <stop offset=".5" stop-color="#213f3f"/>
 <stop offset="1" stop-color="#102d2e"/>
</linearGradient>
<radialGradient id="pa-ao">
 <stop stop-color="#182f2b" stop-opacity=".55"/>
 <stop offset=".58" stop-color="#284437" stop-opacity=".25"/>
 <stop offset="1" stop-color="#314735" stop-opacity="0"/>
</radialGradient>
<circle id="pa-shadow" r="1" fill="url(#pa-ao)"/>
<g id="pa-led">
 <circle r="2" fill="#52786c"/>
 <circle r="1.35" fill="#7bfbca"/>
 <circle cx="-.5" cy="-.5" r=".65" fill="#fff"/>
</g>
"##,
        // Two independently moulded keycaps and an inset power mark on each half.
        r##"<g id="pa-power"><path d="M0-22v7"/><circle cy="18" r="3.5"/></g>
<g id="pa-remote" transform="translate(44 43) rotate(-18)">
 <use href="#pa-shadow" transform="translate(6 11) scale(33 43)"/>
 <use href="#pa-shadow" transform="translate(5 33) scale(26 13)"/>
 <path fill="url(#pa-shell)" d="M-24-16Q-24-35-8-35H7Q24-35 27-19L29 23Q29 43 11 43H0Q-19 43-23 26Z"/>
 <path d="M-20 32Q-15 39-3 39H10Q26 39 27 24L26-18" fill="none" stroke="#6f8075" stroke-opacity=".56"/>
 <rect x="-24" y="-36" width="49" height="73" rx="16" fill="url(#pa-edge)" stroke="#a7afa6" stroke-width=".6"/>
 <rect x="-22" y="-34" width="45" height="69" rx="14" fill="#869289"/>
 <path fill="url(#pa-face)" stroke="url(#pa-edge)" d="M-22-3V-20Q-22-35-7-35H6Q22-35 22-20V-3Q22-1 20-1H-20Q-22-1-22-3Z"/>
 <path fill="url(#pa-face)" stroke="url(#pa-edge)" d="M-22 3Q-22 1-20 1H20Q22 1 22 3V19Q22 34 7 34H-7Q-22 34-22 19Z"/>
 <g fill="none" stroke-linecap="round">
  <use href="#pa-power" stroke="#fff" stroke-width="2.4" y="1"/>
  <use href="#pa-power" stroke="#99a39d" stroke-width="1.9"/>
 </g>
</g>
"##,
        // Neutral On/Off control for devices whose physical form is unknown.
        r##"<g id="pa-control" transform="translate(44 43) rotate(-16)">
 <use href="#pa-shadow" transform="translate(6 14) scale(40 39)"/>
 <use href="#pa-shadow" transform="translate(8 32) scale(29 13)"/>
 <rect x="-24" y="-25" width="61" height="64" rx="17" fill="url(#pa-shell)"/>
 <rect x="-28" y="-28" width="62" height="64" rx="17" fill="url(#pa-barrel)" stroke="#94a296"/>
 <rect x="-31" y="-32" width="62" height="64" rx="17" fill="url(#pa-face)" stroke="url(#pa-edge)" stroke-width="1.5"/>
 <circle cy="-2" r="23" fill="url(#pa-recess)"/>
 <circle cy="-1" r="21.3" fill="url(#pa-edge)" stroke="#b3bbaf" stroke-width=".7"/>
 <path d="M0-15V-3M-7-11A12 12 0 1 0 7-11" fill="none" stroke="#526867" stroke-width="3.4" stroke-linecap="round"/>
 <use href="#pa-led" y="26"/>
</g>
"##,
        // Socket sleeve, recessed face, earthing tabs and the two nickel pins.
        r##"<g id="pa-pin">
 <rect x="24" y="-3.5" width="28" height="7" rx="3.5" fill="url(#pa-steel)"/>
 <ellipse cx="50" rx="2.6" ry="3.3" fill="#8c9b94"/>
 <path d="M51 2q-3-1-2-4" stroke="#ecf0e9" fill="none"/>
</g>
<g id="pa-hole">
 <circle r="4.5" fill="url(#pa-recess)"/>
 <circle r="3.6" fill="#22332f"/>
 <path d="M-2.6 1.8Q0-1 2.6 1.8Q0 5-2.6 1.8" fill="#55655f"/>
</g>
<g id="pa-plug" transform="translate(34 41) rotate(24)">
 <use href="#pa-shadow" transform="translate(20 12) scale(41 32)"/>
 <use href="#pa-shadow" transform="translate(14 23) scale(32 15)"/>
 <use href="#pa-pin" x="5" y="-9"/>
 <use href="#pa-pin" x="1" y="10"/>
 <path d="M15-25H26A18 25 0 0 1 26 25H15" fill="url(#pa-barrel)"/>
 <path d="M0-32H16C49-32 49 32 16 32H0Z" fill="url(#pa-barrel)"/>
 <path d="M15-31C46-31 46 31 15 31" fill="none" stroke="#899589" stroke-width=".8"/>
 <ellipse cx="28" cy="-6" rx="4.2" ry="6.8" fill="url(#pa-recess)"/>
 <ellipse cx="28.5" cy="-6" rx="3.5" ry="5.9" fill="url(#pa-face)"/>
 <use href="#pa-led" x="28" y="6"/>
 <g transform="scale(.81 1) rotate(-40)">
  <circle r="32" fill="url(#pa-face)" stroke="url(#pa-edge)" stroke-width="1.2"/>
  <circle r="25" fill="url(#pa-recess)"/>
  <circle cx="3.6" cy="3" r="20" fill="url(#pa-edge)"/>
  <path id="pa-ground" d="M-4-25V-17Q-4-15-2-15H2Q4-15 4-17V-25" fill="#859287"/>
  <use href="#pa-ground" transform="rotate(180)"/>
  <rect id="pa-tab" x="-2.3" y="-26" width="4.6" height="9" rx="1" fill="url(#pa-steel)"/>
  <use href="#pa-tab" transform="rotate(180)"/>
  <use href="#pa-hole" x="-7" y="3"/><use href="#pa-hole" x="13" y="3"/>
 </g>
</g>
"##,
        // A translucent faceted dome catches a soft square reflection.
        r##"<radialGradient id="pa-lens" cx=".32" cy=".25" r=".76">
 <stop stop-color="#fff"/>
 <stop offset=".45" stop-color="#e5eeea"/>
 <stop offset=".8" stop-color="#a5beb9"/>
 <stop offset=".96" stop-color="#869d9c"/>
 <stop offset="1" stop-color="#c1cfca"/>
</radialGradient>
<path id="pa-facets" d="M-20-8Q0-13 20-8M-16-15Q0-20 16-15M-21 0H21M-20 8Q0 13 20 8M-16 15Q0 20 16 15M-11-18L-12-10M-4-21L-4-10M4-21L4-10M11-18L12-10M-16-9L-17 0M-8-10L-9 0M0-10V0M8-10L9 0M16-9L17 0M-19 0L-18 8M-12 0L-11 9M-4 0L-4 10M4 0L4 10M12 0L11 9M19 0L18 8M-14 9L-12 16M-7 10L-6 17M0 10V18M7 10L6 17M14 9L12 16"/>
<g id="pa-motion" transform="translate(44 43) rotate(13)">
 <use href="#pa-shadow" transform="translate(7 10) scale(39 41)"/>
 <use href="#pa-shadow" transform="translate(8 28) scale(30 13)"/>
 <rect x="-21" y="-27" width="59" height="65" rx="21" fill="url(#pa-shell)"/>
 <rect x="-25" y="-29" width="60" height="65" rx="21" fill="url(#pa-barrel)" stroke="#9faa9e" stroke-width=".8"/>
 <rect x="-30" y="-33" width="60" height="66" rx="22" fill="url(#pa-face)" stroke="url(#pa-edge)" stroke-width="1.6"/>
 <g transform="translate(-1 -4) scale(.95 1)">
  <circle r="24" fill="url(#pa-recess)"/>
  <circle r="22.1" fill="url(#pa-lens)"/>
  <path d="M0-10H8L9 0H0ZM-12 0H-4V10L-11 9ZM11 9L12 0H19L18 8ZM-6 17L-7 10H0V18Z" fill="#fff" opacity=".27"/>
  <path d="M-4-17H4V-11H-4ZM4 0H12L11 9L4 10ZM-17 0L-16-9L-8-10L-9 0Z" fill="#738b89" opacity=".12"/>
  <g fill="none" stroke-width=".8">
   <use href="#pa-facets" stroke="#758d88" opacity=".38"/>
   <use href="#pa-facets" stroke="#fff" x=".7" y=".75" opacity=".8"/>
  </g>
  <path d="M-19-4Q-14-20 2-19L1-12Q-10-12-14-2Z" fill="#fff" opacity=".7"/>
 </g>
 <circle cx="-1" cy="24.5" r="1.6" fill="#7c8883"/>
</g>
"##,
        // Sensor glyphs on smoked glass keep the illustration independent of live readings.
        r##"<g id="pa-climate" transform="translate(44 44) rotate(-16) scale(.97 .94)">
 <use href="#pa-shadow" transform="translate(3 13) scale(45 43)"/>
 <use href="#pa-shadow" transform="translate(3 32) scale(34 15)"/>
 <circle cx="5" cy="8" r="35" fill="url(#pa-shell)"/>
 <circle cx="4" cy="5" r="35.5" fill="url(#pa-barrel)" stroke="#8d9a90" stroke-width=".9"/>
 <path d="M-7 37l1 2m4-2 1 2m4-2 1 2m4-2 1 2m4-3 1 2m4-4 1 2m4-5 1 2m3-6 1 2" stroke="#74847b" stroke-width="2" stroke-linecap="round"/>
 <circle r="35" fill="url(#pa-face)" stroke="url(#pa-edge)" stroke-width="1.6"/>
 <circle cy="-1" r="25" fill="url(#pa-recess)"/>
 <circle cy="-1" r="23.5" fill="url(#pa-glass)"/>
 <path d="M-22 6A23 23 0 0 1 12-21Z" fill="#fff" opacity=".1"/>
 <g fill="none" stroke="#e5f4e8" stroke-width="2.2" stroke-linecap="round">
  <path d="M-11 0V-8a3 3 0 0 1 6 0V0a5.5 5.5 0 1 1-6 0ZM-8-4v8"/>
  <path d="M3 3C3 0 7-5 9-8C11-5 15 0 15 3A6 6 0 1 1 3 3Z" stroke="#8de8d2"/>
 </g>
 <circle cx="-8" cy="4.5" r="2.6" fill="#e5f4e8"/>
</g>
"##,
        r##"<g id="pa-contact" transform="translate(44 43) rotate(-16)">
 <use href="#pa-shadow" transform="translate(-6 9) scale(26 42)"/>
 <use href="#pa-shadow" transform="translate(-7 35) scale(21 11)"/>
 <use href="#pa-shadow" transform="translate(27 10) scale(16 32)"/>
 <g fill="url(#pa-shell)" stroke="#adb6ab" stroke-width=".5">
  <rect x="-24" y="-31" width="36" height="72" rx="13"/>
  <rect x="19" y="-20" width="17" height="51" rx="8"/>
 </g>
 <g fill="url(#pa-face)" stroke="url(#pa-edge)" stroke-width="1.5">
  <rect x="-29" y="-35" width="35" height="71" rx="13"/>
  <rect x="15" y="-24" width="16" height="50" rx="7"/>
 </g>
 <path d="M1 0h6m9 0h4" stroke="#96a49b" stroke-width="2" stroke-linecap="round"/>
 <use href="#pa-led" x="-12" y="-22"/>
 <circle cx="-12" cy="21" r="5.4" fill="url(#pa-recess)"/>
 <circle cx="-12" cy="21.5" r="4.6" fill="url(#pa-face)"/>
</g>
"##,
        // USB radio, brass swivel, rubber antenna and two retaining holes in the plug.
        r##"<linearGradient id="pa-rubber">
 <stop stop-color="#243838"/>
 <stop offset=".25" stop-color="#55726d"/>
 <stop offset=".65" stop-color="#264442"/>
 <stop offset="1" stop-color="#0c2224"/>
</linearGradient>
<path id="pa-vents" d="M-6 10V-4M-2-4V10M2 10V-4M6-4V10" stroke-linecap="round" stroke-width="2"/>
<g id="pa-gateway" transform="translate(46 46) rotate(34)">
 <use href="#pa-shadow" transform="translate(9 6) scale(24 47)"/>
 <use href="#pa-shadow" transform="translate(7 29) scale(16 19)"/>
 <path d="M-10 20V45L9 45L14 42V20Z" fill="#75857e"/>
 <path d="M-10 20V45H9V20Z" fill="url(#pa-steel)"/>
 <path d="M-9 28H8V44H-9Z" fill="url(#pa-barrel)"/>
 <path d="M-7 34H-3V39H-7ZM2 34H6V39H2Z" fill="#344944"/>
 <path d="M-3-20V-42Q-3-48 2-48Q7-48 7-42V-20" fill="url(#pa-rubber)" stroke="#47605e" stroke-width=".8"/>
 <path d="M0-43V-25" fill="none" stroke="#819893" stroke-width=".65" stroke-linecap="round"/>
 <rect x="-4" y="-23" width="12" height="10" rx="2" fill="#b8803b"/>
 <path d="M-2-22v8m2-8v8m2-8v8m2-8v8" stroke="#fcd285"/>
 <rect x="-11" y="-14" width="32" height="44" rx="5" fill="#0c2021"/>
 <path d="M12-16Q21-15 21-8V23L14 20Z" fill="#1b3737"/>
 <rect x="-15" y="-17" width="31" height="43" rx="5" fill="url(#pa-glass)" stroke="#68847e"/>
 <path d="M-13 17V-10Q-13-15-9-15H10" fill="none" stroke="#829790"/>
 <path d="M-14 20H16L20 23" fill="none" stroke="#081f20" stroke-width="1.3"/>
 <use href="#pa-vents" x=".7" y=".7" stroke="#4e6a65"/>
 <use href="#pa-vents" stroke="#102a2c"/>
 <use href="#pa-led" x="-8" y="-10"/>
</g>
"##,
        r##"<g id="pa-other" transform="translate(45 43) rotate(-16)">
 <use href="#pa-shadow" transform="translate(3 15) scale(40 38)"/>
 <rect x="-27" y="-18" width="64" height="57" rx="16" fill="url(#pa-shell)"/>
 <rect x="-29" y="-23" width="64" height="57" rx="16" fill="url(#pa-barrel)" stroke="#919f95"/>
 <rect x="-32" y="-28" width="64" height="57" rx="16" fill="url(#pa-face)" stroke="url(#pa-edge)" stroke-width="2"/>
 <path d="M-11 6L0-10L11 6Z" fill="none" stroke="#acb7ac" stroke-width="2.3"/>
 <g fill="#81928b">
  <circle cy="-10" r="4"/><circle cx="-11" cy="6" r="4"/><circle cx="11" cy="6" r="4"/>
 </g>
 <use href="#pa-led" x="3" y="33"/>
</g>
</defs></svg>"##
    )
}
