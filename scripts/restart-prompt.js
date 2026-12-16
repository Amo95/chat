// Asks whether to restart Chat after install-app.sh replaces a running build.
// Run with: osascript -l JavaScript restart-prompt.js ICON_PATH [BUILD_LINE]
// Prints "restart" or "later". Later, Escape and no answer within a minute all
// print "later".

ObjC.import('Cocoa');

const WIDTH = 380;
const TIMEOUT_SECONDS = 60;

function rgb(hex) {
  return $.NSColor.colorWithSRGBRedGreenBlueAlpha(
    ((hex >> 16) & 255) / 255, ((hex >> 8) & 255) / 255, (hex & 255) / 255, 1);
}

const BRAND = rgb(0xd6330a);
const PALETTE = {
  light: { background: 0xfffdf9, title: 0x1d1d1f, body: 0x5c5a56, pill: 0xf3efe8, rule: 0xeee8de, plain: 0xffffff, edge: 0xddd6cb },
  dark: { background: 0x1b1a18, title: 0xf1ece4, body: 0xa8a39a, pill: 0x262421, rule: 0x2a2825, plain: 0x22211f, edge: 0x3a3733 },
};

ObjC.registerSubclass({
  name: 'ChatRestartPrompt',
  methods: {
    'restart:': { types: ['void', ['id']], implementation: () => $.NSApp.stopModalWithCode(1) },
    'later:': { types: ['void', ['id']], implementation: () => $.NSApp.stopModalWithCode(0) },
  },
});

function label(text, font, color, width) {
  const field = $.NSTextField.wrappingLabelWithString(text);
  field.font = font;
  field.textColor = color;
  const height = field.cell.cellSizeForBounds($.NSMakeRect(0, 0, width, 10000)).height;
  field.frame = $.NSMakeRect(0, 0, width, Math.ceil(height));
  return field;
}

function fill(color, radius) {
  const box = $.NSBox.alloc.initWithFrame($.NSMakeRect(0, 0, 0, 0));
  box.boxType = $.NSBoxCustom;
  box.titlePosition = $.NSNoTitle;
  box.borderWidth = 0;
  box.cornerRadius = radius;
  box.fillColor = color;
  box.contentViewMargins = { width: 0, height: 0 };
  return box;
}

// A button drawn in exact colours, whatever macOS would tint it, with its
// shortcut in a quieter style after the title.
function button(title, hint, action, target, color, background, edge) {
  const b = $.NSButton.buttonWithTitleTargetAction(title, target, action);
  b.bordered = false;
  // JXA cannot call initWithString: on this class cluster, so fill an empty one.
  const text = $.NSMutableAttributedString.alloc.init;
  text.mutableString.setString(title + '  ' + hint);
  const all = { location: 0, length: title.length + 2 + hint.length };
  const tail = { location: title.length + 2, length: hint.length };
  text.addAttributeValueRange($.NSFontAttributeName, $.NSFont.systemFontOfSizeWeight(13, 0.23), all);
  text.addAttributeValueRange($.NSForegroundColorAttributeName, color, all);
  text.addAttributeValueRange($.NSFontAttributeName, $.NSFont.systemFontOfSize(11), tail);
  text.addAttributeValueRange($.NSForegroundColorAttributeName, color.colorWithAlphaComponent(0.65), tail);
  b.attributedTitle = text;
  const width = Math.ceil(text.size.width) + 28;
  b.frame = $.NSMakeRect(0, 0, width, 30);
  const box = fill(background, 8);
  box.borderWidth = edge ? 1 : 0;
  if (edge) box.borderColor = edge;
  box.frame = $.NSMakeRect(0, 0, width, 30);
  return { box, button: b };
}

// Lays out the panel top-down, then flips each frame into AppKit's
// bottom-up coordinates once the height is known.
function build(iconPath, buildLine, dark) {
  const p = dark ? PALETTE.dark : PALETTE.light;
  const target = $.ChatRestartPrompt.alloc.init;
  const textX = 78;
  const textWidth = WIDTH - textX - 20;
  const placed = [];
  const place = (view, x, top) => { placed.push([view, x, top]); return top + view.frame.size.height; };

  const icon = $.NSImageView.imageViewWithImage($.NSImage.alloc.initWithContentsOfFile(iconPath));
  icon.imageScaling = $.NSImageScaleProportionallyUpOrDown;
  icon.frame = $.NSMakeRect(0, 0, 48, 48);
  const iconBottom = place(icon, 18, 18);

  let y = place(label('New build installed', $.NSFont.systemFontOfSizeWeight(14, 0.3), rgb(p.title), textWidth), textX, 22);
  y = place(label('Restart Chat to start using it. Agents that are running stop when Chat quits.',
    $.NSFont.systemFontOfSize(12.5), rgb(p.body), textWidth), textX, y + 4);

  if (buildLine) {
    const text = $.NSTextField.labelWithString(buildLine);
    text.font = $.NSFont.monospacedSystemFontOfSizeWeight(11, 0);
    text.textColor = rgb(p.body);
    text.lineBreakMode = $.NSLineBreakByTruncatingMiddle;
    text.sizeToFit;
    const w = Math.min(Math.ceil(text.frame.size.width), textWidth - 14);
    text.frame = $.NSMakeRect(7, 3, w, 14);
    const pill = fill(rgb(p.pill), 6);
    pill.frame = $.NSMakeRect(0, 0, w + 14, 20);
    pill.contentView.addSubview(text);
    y = place(pill, textX, y + 10);
  }

  const ruleTop = Math.max(y, iconBottom) + 16;
  const rule = fill(rgb(p.rule), 0);
  rule.frame = $.NSMakeRect(0, 0, WIDTH, 1);
  place(rule, 0, ruleTop);

  const restart = button('Restart Chat', '↩', 'restart:', target, $.NSColor.whiteColor, BRAND);
  restart.button.keyEquivalent = '\r';
  const later = button('Later', 'esc', 'later:', target, rgb(p.title), rgb(p.plain), rgb(p.edge));
  later.button.keyEquivalent = '\u001b';
  const footerTop = ruleTop + 1;
  let x = WIDTH - 16;
  for (const b of [restart, later]) {
    x -= b.box.frame.size.width;
    place(b.box, x, footerTop + 12);
    place(b.button, x, footerTop + 12);
    x -= 8;
  }

  const height = footerTop + 54;
  const window = $.NSWindow.alloc.initWithContentRectStyleMaskBackingDefer(
    $.NSMakeRect(0, 0, WIDTH, height),
    $.NSWindowStyleMaskTitled | $.NSWindowStyleMaskFullSizeContentView,
    $.NSBackingStoreBuffered, false);
  window.title = 'Restart Chat';
  window.titleVisibility = $.NSWindowTitleHidden;
  window.titlebarAppearsTransparent = true;
  window.movableByWindowBackground = true;
  window.appearance = $.NSAppearance.appearanceNamed(dark ? $.NSAppearanceNameDarkAqua : $.NSAppearanceNameAqua);
  window.backgroundColor = rgb(p.background);
  window.level = $.NSFloatingWindowLevel;
  for (const kind of [$.NSWindowCloseButton, $.NSWindowMiniaturizeButton, $.NSWindowZoomButton]) {
    window.standardWindowButton(kind).hidden = true;
  }
  const content = window.contentView;
  for (const [view, vx, top] of placed) {
    const s = view.frame.size;
    view.frame = $.NSMakeRect(vx, height - top - s.height, s.width, s.height);
    content.addSubview(view);
  }
  window.initialFirstResponder = restart.button;
  window.center;
  return { window, target };
}

function run(argv) {
  $.NSApplication.sharedApplication;
  $.NSApp.setActivationPolicy($.NSApplicationActivationPolicyAccessory);
  const dark = ObjC.unwrap($.NSUserDefaults.standardUserDefaults.stringForKey('AppleInterfaceStyle')) === 'Dark';
  const { window, target } = build(argv[0], argv[1] || '', dark);
  const timer = $.NSTimer.timerWithTimeIntervalTargetSelectorUserInfoRepeats(
    TIMEOUT_SECONDS, target, 'later:', $(), false);
  $.NSRunLoop.currentRunLoop.addTimerForMode(timer, $.NSModalPanelRunLoopMode);
  $.NSApp.activateIgnoringOtherApps(true);
  window.makeKeyAndOrderFront($());
  const code = $.NSApp.runModalForWindow(window);
  window.orderOut($());
  // JXA hands the response code back as a string.
  return Number(code) === 1 ? 'restart' : 'later';
}
