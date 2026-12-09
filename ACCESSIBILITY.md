# Accessibility

WaveFlow is a music player for your own files. It should be usable whether you work with a mouse, a keyboard, a screen reader, large text, high contrast or reduced motion, and in any of its 17 languages, Arabic included, which reads right to left.

This page says what WaveFlow does today, what we know does not work well yet, and how to tell us about a barrier. It describes what you experience, not a list of standards.

**Where we stand.** No accessibility audit or formal evaluation of WaveFlow has been done. We use the [Web Content Accessibility Guidelines (WCAG) 2.2](https://www.w3.org/TR/WCAG22/) at level AA as the direction we work towards, not as a claim that WaveFlow meets them.

## What WaveFlow does today

- **Dialogs.** When a dialog opens, the keyboard focus moves into it and stays there while you press Tab. Escape closes it, and only the one on top when one dialog is opened over another. When it closes, the focus goes back to where it was.
- **Visible keyboard focus.** A control you reach with the keyboard shows a ring around it, in every skin. A control you clicked does not, so the ring always means the keyboard is there.
- **Keyboard shortcuts.** Play and pause, previous and next, mute, shuffle, repeat, like, the lyrics, the search field, full screen and more have keys, and you can change each of them in Settings → Keyboard shortcuts.
- **Shortcuts from any application.** In the same place, you can give play and pause, next, previous, like and volume a combination that works while WaveFlow is in the background. None is set by default, so WaveFlow never takes a key from another application without your say.
- **Context menus from the keyboard.** The Menu key, or Shift+F10, opens on the focused row the same menu a right-click opens.
- **Sliders.** The position in the track and the volume move with the arrow keys, and Home and End jump to either end. Page Up and Page Down move the position by 30 seconds.
- **Single-click playback.** Lists play a track on a double-click by default; a setting makes one click enough.
- **Interface size.** Ctrl+= and Ctrl+- (Cmd on macOS) enlarge or shrink the whole interface from half its size to twice its size, and Ctrl+0 resets it. Text stays sharp, since the page itself is scaled, not an image of it.
- **Contrast.** Settings → Appearance → Readability → Contrast follows your system's contrast preference by default, and can be set to High whatever the system says. High makes secondary text darker or lighter, removes background blur, draws a thicker focus outline and gives switches and checkboxes an edge and a mark, so "on" is not shown by colour alone.
- **Visual effects.** In the same place, Reduced draws every surface flat: no blur, no glass, no glow, no ambient animation, the layout and the colours unchanged. Automatic picks Reduced on its own when the interface is drawn without a graphics processor, where those effects make it slow.
- **Reduced motion.** When your system asks for reduced motion, ambient animations and loading spinners stand still, entrances appear in place instead of rising, and moving artwork (short looping videos and animated covers) is not shown.
- **Lyrics motion.** Lyrics highlight the line and the word being sung. The livelier motion, where lines glide one after the other and each word rises as it is sung, is off by default, and stays off under reduced motion even when switched on.
- **Right-to-left.** In Arabic the whole layout is mirrored: sidebars, menus and reading order follow the direction of the text, while timelines, sliders and playback buttons keep the direction of time.
- **Names for controls.** Buttons that show only an icon are given a name in your language for assistive technology; if you find one without, please tell us. Notices such as "added to the queue" or a playback error are announced as they appear.
- **The mini-player.** Its controls appear when you hover over it and also when the keyboard focus reaches them.
- **The desktop lyrics window.** It opens without taking the keyboard from the application you are using. Once locked, it lets every click through to what is underneath; you unlock it from the tray icon, the "⋯" menu of the player bar, or Settings, and it always opens unlocked. Its text size goes from 20 to 72 pixels, with its colours, outline and background of your choosing.
- **A calmer skin.** Studio is the flattest of the six skins. If a skin ever leaves the window unusable, starting WaveFlow with `--safe-mode` opens it in Studio.

## Priorities

When we decide what to fix first, we look at:

1. Anything that stops you from playing your music at all with your way of working: starting, pausing and choosing what plays, from the keyboard or with assistive technology.
2. Getting around: the library, search, playlists, the queue and Settings.
3. Reading: contrast, text size, and information shown by colour alone.
4. Motion and effects that can make the app uncomfortable or slow to use.
5. Everything else, in the order people report it.

## Contributor expectations

If you change the interface, please:

- Make every new control reachable and usable from the keyboard, and keep its focus ring visible.
- Give a button that shows only an icon an `aria-label`, written through the translation files like any other string, in all 17 locales.
- Open every dialog through the shared [`useModalA11y`](src/hooks/useModalA11y.ts) hook rather than handling Escape and focus yourself ([why](docs/architecture/invariants.md#modal-accessibility)).
- Place things with logical sides (start and end, not left and right), so Arabic mirrors correctly ([how](docs/architecture/invariants.md#a-side-follows-the-reading-direction)).
- Let new animation stop under `prefers-reduced-motion` and under the Reduced visual effects level, and give any new glass or blurred surface its opaque version in the high-contrast block of its skin ([details](docs/features/ui.md#high-contrast)).
- Never carry meaning by colour alone.
- Try the change with the keyboard only, and with High contrast and Reduced effects switched on.

The pull request template has these as a checklist.

## Reporting accessibility issues

Open an issue with the [accessibility form](https://github.com/InstaZDLL/WaveFlow/issues/new?template=accessibility.yml). It asks what you were trying to do, what happened, your system, your WaveFlow version, the skin you use and how you use your computer (keyboard, screen reader, magnifier, voice control, switch, or anything else). Screenshots are welcome but never required.

You never need to tell us about a disability or any health condition. Describe what you tried and what got in the way; that is all we need. You can write in your own language.

### Severity

The maintainer gives each report one of these levels when reading it:

| Level        | What it means                                                                                                                   |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------- |
| **Blocking** | You cannot do the task at all with your way of working: for example you cannot start playback, or the focus is stuck somewhere. |
| **Serious**  | You can do it, but only through a workaround, with someone else's help, or with a great deal of effort.                         |
| **Moderate** | It works, but it is confusing or slow: a control with no name, text that is hard to read, an order that makes no sense.         |
| **Minor**    | A rough edge that does not get in the way of the task.                                                                          |

### How we respond

WaveFlow is maintained by one person, so the commitments are modest ones we can keep:

- A report is acknowledged within about a week.
- Blocking and serious problems go ahead of new features.
- A fix ships in a regular release. If it needs your confirmation, the beta channel in Settings can bring it to you sooner.
- If something cannot be fixed soon, we say why and, where there is one, suggest a way around it in the issue.

## Ownership and maintenance

Accessibility in WaveFlow is the maintainer's responsibility, [InstaZDLL](https://github.com/InstaZDLL), together with every contributor whose change touches the interface. This page is updated in the same change as anything that makes it wrong.

## Supported environments

WaveFlow runs on Windows 10 and 11, macOS, and Linux, under X11 or Wayland. The interface is drawn by the web view each system provides (WebView2 on Windows, WebKit on macOS, WebKitGTK on Linux), so assistive technology reaches it through that system's own accessibility interface.

What has been checked so far was checked by hand, with the change that added or fixed it: the keyboard focus ring in each skin, the right-to-left layout in Arabic, High contrast, and how smoothly Reduced effects draws on a machine without a graphics processor. There has been no structured pass with a screen reader on any system.

## Known limitations

- **Screen readers.** Controls carry names and the main notices are announced, but WaveFlow has not been tried end to end with a screen reader. Expect rough patches, and please tell us about them.
- **Long lists.** Only the rows near the visible part of a long list exist on the page at a time. A screen reader cannot tell how many tracks the list holds, and reading on past the loaded rows needs scrolling.
- **Lyrics scrolling.** With the default lyrics motion, the lyrics still glide smoothly to each new line when your system asks for reduced motion.
- **Sung lyrics.** The line and the word being sung are told apart from the rest by colour and brightness only.
- **Playlist headers.** On a playlist whose header is coloured from its cover, in the dark theme, the small label and the counts around the title are held to a contrast of at least 3:1 rather than 4.5:1, with a soft shadow under them. That keeps the colour of the cover visible; the light theme holds 4.5:1.
- **System colour themes.** WaveFlow has not been checked under the operating system's forced-colour modes, such as Windows contrast themes. Its own High contrast setting is the supported route.
- **Desktop lyrics on Wayland.** Under GNOME on Wayland, the desktop lyrics window cannot stay above other windows or keep its position. Settings → Appearance → Windows → Run through XWayland fixes both.
- **Shortcuts from any application on Wayland.** They need the desktop's global shortcuts portal; on a desktop without it, that card says they are unavailable.
- **A few names in English.** A small number of controls still have an English name for assistive technology whatever the interface language.

## Feedback and improvements

Ideas that would make WaveFlow easier to use are welcome in [Discussions › Ideas](https://github.com/InstaZDLL/WaveFlow/discussions/categories/ideas), and barriers in the [accessibility form](https://github.com/InstaZDLL/WaveFlow/issues/new?template=accessibility.yml). If something on this page is wrong, an issue or a pull request that corrects it is just as welcome.
