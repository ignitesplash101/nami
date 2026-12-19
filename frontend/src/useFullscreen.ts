import { useCallback, useEffect, useRef, useState } from "react";
import type { RefObject } from "react";
import {
  clearActiveExpandedCard,
  closeExpandedCard,
  exitNativeFullscreenIfOwnerWillHide,
  setActiveExpandedCard
} from "./fullscreenRegistry";
import type { ExpandedCardHandle, VisibilityTransition } from "./fullscreenRegistry";
import { useFocusTrap } from "./useFocusTrap";

export { closeExpandedCard, exitNativeFullscreenIfOwnerWillHide };
export type { VisibilityTransition };

export interface FullscreenOptions {
  /** Names what expands ("contribution waterfall"), used as the modal
   * `aria-label` in the expanded-card fallback. */
  surface: string;
}

/** Fullscreen for chart cards, with two presentation modes on the SAME node:
 * the native Fullscreen API where available, and an app-owned "expanded card"
 * modal fallback where it is absent (iPhone Safari: `document.fullscreenEnabled`
 * falsy) or rejects at runtime. Callers must not care which mode is active —
 * `isFullscreen` is true in both. A transition dispatches a window resize next
 * frame so responsive charts / useScrollFade re-fit both ways. */
export function useFullscreen(
  ref: RefObject<HTMLElement>,
  options?: FullscreenOptions
): {
  isFullscreen: boolean;
  toggle: () => void;
  supported: boolean;
} {
  const supported =
    typeof document !== "undefined" && Boolean(document.fullscreenEnabled);
  const [nativeFullscreen, setNativeFullscreen] = useState(false);
  const [cardExpanded, setCardExpanded] = useState(false);
  const wasFullscreen = useRef(false);
  const surfaceRef = useRef(options?.surface ?? "");
  surfaceRef.current = options?.surface ?? "";

  useEffect(() => {
    if (!supported) return;
    const onChange = () => {
      const next =
        document.fullscreenElement != null && document.fullscreenElement === ref.current;
      // `fullscreenchange` fires on `document` for every hook instance on
      // every transition — dispatch the resize only when THIS element's own
      // state actually flipped, or many mounted cards would fan out one real
      // transition into a resize storm. Compared via ref, NOT inside the
      // setNativeFullscreen updater: StrictMode double-invokes updaters in dev,
      // which would dispatch twice; the event handler itself runs once.
      if (wasFullscreen.current !== next) {
        wasFullscreen.current = next;
        requestAnimationFrame(() => window.dispatchEvent(new Event("resize")));
      }
      setNativeFullscreen(next);
    };
    document.addEventListener("fullscreenchange", onChange);
    return () => document.removeEventListener("fullscreenchange", onChange);
  }, [ref, supported]);

  const collapse = useCallback(() => setCardExpanded(false), []);
  const expand = useCallback(() => {
    // Singleton: displace any other expanded card in the same batch so exactly
    // one card is ever open.
    closeExpandedCard();
    setCardExpanded(true);
  }, []);

  // Focus containment while the fallback modal is open (Tab-cycling only; the
  // effect below owns capture/restore + scroll-lock + Esc).
  useFocusTrap(ref, cardExpanded);

  useEffect(() => {
    if (!cardExpanded) return;
    const node = ref.current;
    if (!node) return;
    const root = document.documentElement;

    const handle: ExpandedCardHandle = { collapse };
    setActiveExpandedCard(handle);

    // Mirror OverlayShell: capture the opener to restore focus to on exit.
    const opener = document.activeElement;

    const prevRole = node.getAttribute("role");
    const prevAriaModal = node.getAttribute("aria-modal");
    const prevAriaLabel = node.getAttribute("aria-label");

    node.classList.add("is-card-expanded");
    root.classList.add("has-expanded-card");
    node.setAttribute("role", "dialog");
    node.setAttribute("aria-modal", "true");
    node.setAttribute("aria-label", surfaceRef.current);

    // Mirror useOverlay's exact scroll-lock mechanism.
    const prevOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") collapse();
    };
    window.addEventListener("keydown", onKeyDown);

    requestAnimationFrame(() => window.dispatchEvent(new Event("resize")));

    return () => {
      node.classList.remove("is-card-expanded");
      root.classList.remove("has-expanded-card");
      if (prevRole === null) node.removeAttribute("role");
      else node.setAttribute("role", prevRole);
      if (prevAriaModal === null) node.removeAttribute("aria-modal");
      else node.setAttribute("aria-modal", prevAriaModal);
      if (prevAriaLabel === null) node.removeAttribute("aria-label");
      else node.setAttribute("aria-label", prevAriaLabel);
      document.body.style.overflow = prevOverflow;
      window.removeEventListener("keydown", onKeyDown);
      clearActiveExpandedCard(handle);
      if (opener instanceof HTMLElement) opener.focus();
      requestAnimationFrame(() => window.dispatchEvent(new Event("resize")));
    };
  }, [cardExpanded, ref, collapse]);

  const toggle = useCallback(() => {
    const node = ref.current;
    if (!node) return;

    if (cardExpanded) {
      collapse();
      return;
    }

    if (!supported) {
      expand();
      return;
    }

    if (document.fullscreenElement === node) {
      void Promise.resolve(document.exitFullscreen()).catch(() => {});
    } else {
      void node.requestFullscreen().catch(() => {
        // Native rejected at runtime (permission/policy): fall back to the
        // app-owned modal so the affordance is never a dead button.
        expand();
      });
    }
  }, [ref, cardExpanded, supported, collapse, expand]);

  return { isFullscreen: nativeFullscreen || cardExpanded, toggle, supported };
}

/** Pure fullscreen chart-height rule shared by every fullscreen-capable
 * chart: inline uses `base`; fullscreen reclaims the viewport minus room for
 * heading/controls, floored so a short viewport never collapses the chart.
 * `h` prefers an explicit `viewportHeight` (from `useViewportHeight`, so it
 * tracks orientation/chrome changes), falls back to a live
 * `window.innerHeight` read, then 800 — never NaN. */
export function fullscreenChartHeight(
  isFullscreen: boolean,
  base: number,
  viewportHeight?: number
): number {
  if (!isFullscreen) return base;
  const h =
    typeof viewportHeight === "number" && Number.isFinite(viewportHeight) && viewportHeight > 0
      ? viewportHeight
      : typeof window !== "undefined" && Number.isFinite(window.innerHeight)
        ? window.innerHeight
        : 800;
  return Math.max(420, h - 260);
}

/** Tracks `window.innerHeight` reactively while `active`, `undefined`
 * otherwise. Chart cards only need this while actually fullscreen — orientation
 * changes and mobile browser-chrome show/hide (address bar collapse) resize
 * the viewport without any other trigger firing, so `fullscreenChartHeight`
 * needs a live value to recompute against. */
export function useViewportHeight(active: boolean): number | undefined {
  const [height, setHeight] = useState<number | undefined>(undefined);

  useEffect(() => {
    if (!active || typeof window === "undefined") {
      setHeight(undefined);
      return;
    }
    const update = () => setHeight(window.innerHeight);
    update();
    window.addEventListener("resize", update);
    window.visualViewport?.addEventListener("resize", update);
    return () => {
      window.removeEventListener("resize", update);
      window.visualViewport?.removeEventListener("resize", update);
    };
  }, [active]);

  return height;
}
