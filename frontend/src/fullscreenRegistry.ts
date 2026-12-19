/** At most one expanded card app-wide. A fixed-position card over the app is
 * modally exclusive by nature, and the app allows only ONE window-level Esc
 * owner at a time — so the singleton doubles as the mutual-exclusion handle the
 * overlay manager clears before opening a drawer/palette. */
export interface ExpandedCardHandle {
  collapse: () => void;
}

let activeCard: ExpandedCardHandle | null = null;

export function setActiveExpandedCard(handle: ExpandedCardHandle): void {
  activeCard = handle;
}

export function clearActiveExpandedCard(handle: ExpandedCardHandle): void {
  if (activeCard === handle) activeCard = null;
}

/** Collapse the currently expanded card, if any. Safe no-op when none is open.
 * Called by the overlay manager so a drawer/palette never coexists with an
 * expanded card (two window-level Esc owners must never overlap). */
export function closeExpandedCard(): void {
  activeCard?.collapse();
}

export interface VisibilityTransition {
  /** Mounted container whose selected child is changing (area tabs or result tabs). */
  scope: Element | null;
  /** Child that will remain visible after the programmatic navigation. */
  nextVisible: Element | null;
}

/** Exit native fullscreen only when a programmatic area/tab change will hide
 * its owner. A Drivers waterfall that remains inside every affected visible
 * panel stays fullscreen; fullscreen outside an unrelated changing scope is
 * likewise untouched. The app-owned fallback is handled separately by
 * closeExpandedCard(), because it must release its own scroll lock eagerly. */
export function exitNativeFullscreenIfOwnerWillHide(
  transitions: VisibilityTransition[]
): boolean {
  if (typeof document === "undefined") return false;
  const owner = document.fullscreenElement;
  if (!owner) return false;

  const willHide = transitions.some(
    ({ scope, nextVisible }) =>
      scope?.contains(owner) === true && nextVisible?.contains(owner) !== true
  );
  if (!willHide || typeof document.exitFullscreen !== "function") return false;

  void Promise.resolve(document.exitFullscreen()).catch(() => {});
  return true;
}
