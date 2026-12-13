# Review modes

> Part of the `apple-design` skill, moved out of `SKILL.md` so it loads only when needed. Read it for a
> specialized review or when asked to improve or redesign. The review process, the five lenses, the report
> format and the working rules in `SKILL.md` still apply. A page name in backticks is a HIG page, as in
> `SKILL.md`.

## Specialized review modes

- **App icon.** `app-icons`, `icons`. Layered composition, clear edges, centered content,
  filled overlapping shapes, no text unless essential, no UI replicas, dark and tinted variants
  built from the light icon.
- **Accessibility audit.** `accessibility`, `voiceover`, `typography`, `color`,
  `motion`. Walk every item in Lens 1, then screen reader order and labels, keyboard-only
  paths, Switch Control, captions, and haptic or visual doubles for audio cues.
- **Dark mode.** `dark-mode`, `color`, `materials`. Semantic colors, softened whites,
  both appearances tested, icons and images checked, no app-level appearance toggle.
- **Liquid Glass.** [`liquid-glass.md`](liquid-glass.md), `materials`, `color`, then the component pages in
  play. Use the checklist in the curated guide, and [`code-audit.md`](code-audit.md) when you have the
  code. Trigger on "Liquid Glass", "glassmorphism", "frosted", "blur", or any translucent bar.
- **Apple Pay.** `apple-pay`, `buttons`, and [`code-audit.md`](code-audit.md). Any Apple Pay
  button not drawn by Apple's API, any mark not Apple's unaltered artwork, the Apple logo standing
  in for the word Apple, or a text-only Apple Pay option beside logos is Critical: App Store Review
  Guideline 4.9 rejects it. Include web checkouts the app opens.
- **Code audit.** When given source code or a repository, follow [`code-audit.md`](code-audit.md):
  search, read each match, and cite `path:line` beside the guideline. It covers Apple Pay,
  Liquid Glass, and iPhone Duo in code; the lenses above still apply to the rest.
- **Navigation structure.** `tab-bars`, `sidebars`, `split-views`, `toolbars`,
  `searching`, `layout`. Map the hierarchy, count tabs and levels, check that every section
  is reachable, that the current location is always visible, and that tablet, desktop, and iPhone
  Duo widths convert sensibly.
- **iPhone Duo.** `designing-for-iphone-duo`, `split-views`, `toolbars`, `tab-bars`.
  Walk the outer display, the inner display, a partial fold, and Split View through every rule on
  the page, starting with fixed widths where size classes belong, functions that differ between
  displays, bars pulled off the system's default placement, and essential content under a camera
  or across the fold. Apple's automatic adaptations cover standard components; custom ones,
  including bars and dialogs drawn by Flutter or in JavaScript, adapt only through the framework
  or your code. With the code in hand, run the iPhone Duo table in [`code-audit.md`](code-audit.md).
- **Onboarding and permissions.** `onboarding`, `launching`, `managing-accounts`,
  `privacy`. Launch instantly, teach through use, delay sign-in, ask for permission in context
  with an honest purpose string, never advertise on launch.
- **Forms and data entry.** `entering-data`, `text-fields`, `pickers`, `toggles`,
  `virtual-keyboards`, `keyboards`. Right keyboard type, hints in fields, dynamic
  validation, sensible tab order, choices over typing.
- **Generative AI UX.** `generative-ai`, `machine-learning`. Disclosure, expectations,
  control, refine and revert, hallucination awareness, permission before irreversible actions,
  a graceful experience when the feature is off.
- **Widgets and Live Activities.** `widgets`, `live-activities`, `notifications`.
  Glanceable content that is not just a launcher, every rendering mode and appearance (full-color,
  accented, vibrant; light, dark, clear, tinted), a removable background for StandBy, CarPlay, and
  Apple HomeView, and every Live Activity presentation, with compact and minimal views that fit a
  28 pt circle when the Dynamic Island is limited in width, as on iPhone in landscape.
- **Component check.** Any single component: load its page and review against its best practices
  and platform sections.

## Design improvement mode

When asked to improve, redesign, or "make it look less generic", review first, then work like a
studio.

1. **Ground it in the subject.** Name the product, its audience, and the screen's single job.
   Draw the visual world from the subject's own materials, artifacts, and vernacular, and from
   anything you know about the user's brand.
2. **Plan a compact token system** before touching layout:
   - **Color**: four to six named hex values with roles (surface, content, accent, signal), each
     with light and dark variants and a contrast figure against its surface.
   - **Type**: a display face used with restraint, a body face, and a utility face for data if
     needed. Keep body text at or above platform minimums and show the scale.
   - **Layout**: one sentence and an ASCII wireframe of the key screen at compact and regular
     widths.
   - **Signature**: the single element the design will be remembered by, and why it belongs to
     this product.
   - **Motion**: one orchestrated moment if it serves the subject, otherwise none.
3. **Critique the plan before proposing it.** Would you have produced this same plan for a similar
   brief about a different product? Then it is a default. Revise it and say what changed and why.
   If the plan already reads as specific to this product, say so and keep it. Check it against the
   platform: navigation and controls still use system components and conventions.
4. **Propose fixes as concrete changes** in the user's framework: exact colors with contrast
   ratios, exact type styles, the named system component that replaces the custom one, the
   property to set. Not "fix the contrast" but "body text from #999999 to #595959 on white,
   7.0:1".
5. **Sequence the work**: accessibility, then conventions, then craft, then polish.
6. **Critique again.** Look for one thing to remove, and say if there is none. Confirm the quality
   floor: responsive down to the smallest supported width, visible keyboard focus on desktop,
   reduced motion and reduced transparency respected, the largest text size survivable.
