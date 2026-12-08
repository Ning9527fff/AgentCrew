/**
 * Whether a keydown belongs to an IME composition (e.g. Enter confirming pinyin letters as "Me").
 * WebKit (Tauri on macOS) fires `compositionend` before that keydown, so `isComposing` is already
 * false; only `keyCode === 229` still marks it as IME-handled.
 */
export function isImeKeyEvent(nativeEvent: { isComposing?: boolean; keyCode?: number }): boolean {
  return !!nativeEvent.isComposing || nativeEvent.keyCode === 229;
}
