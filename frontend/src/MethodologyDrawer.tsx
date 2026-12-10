import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import ReactMarkdown from "react-markdown";
import { useLanguage } from "./i18n";
import { scrollBehavior } from "./motion";
import { OverlayShell } from "./OverlayShell";

interface MethodologySection {
  title: string;
  slug: string;
  summary: string;
  body: string;
  hasExample: boolean;
}

function cleanMarkdownPreview(raw: string): string {
  const plain = raw
    .replace(/^>\s*/gm, "")
    .replace(/^[-*+]\s+/gm, "")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/__([^_]+)__/g, "$1")
    .replace(/\*([^*]+)\*/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
  return plain.length > 260 ? plain.slice(0, 257).trimEnd() + "…" : plain;
}

function parseMethodologySections(
  markdown: string,
  defaultTitle = "Overview"
): MethodologySection[] {
  return markdown
    .split(/\n---\n/)
    .filter((s) => s.trim())
    .map((rawSection, index) => {
      const slugComment = rawSection.match(/<!--\s*slug:\s*([a-z0-9-]+)\s*-->/i);
      const section = rawSection.replace(/<!--\s*slug:\s*[a-z0-9-]+\s*-->\s*/gi, "").trim();
      const headingMatch = section.match(/^#+\s+(.+)/m);
      const title = headingMatch?.[1] ?? defaultTitle;
      const derivedSlug = title
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, "-")
        .replace(/(^-|-$)/g, "");
      const slug = slugComment?.[1]?.toLowerCase() || derivedSlug || `section-${index}`;
      const afterHeading = section.replace(/^#+\s+.+\n?/, "").trim();
      const paragraphs = afterHeading.split(/\n\n/);
      const summary = cleanMarkdownPreview(paragraphs[0] ?? "");
      const hasExample = /worked example|具体例/i.test(section);
      return { title, slug, summary, body: section, hasExample };
    });
}

export function MethodologyDrawer({
  markdown,
  isOpen,
  initialSection,
  onClose
}: {
  markdown: string;
  isOpen: boolean;
  initialSection: string | null;
  onClose: () => void;
}) {
  const { lang, t } = useLanguage();
  const sections = useMemo(
    () => parseMethodologySections(markdown, lang === "ja" ? "概要" : "Overview"),
    [markdown, lang]
  );
  const [activeSlug, setActiveSlug] = useState<string | null>(null);
  const [expandedSlugs, setExpandedSlugs] = useState<Set<string>>(new Set());
  const bodyRef = useRef<HTMLDivElement>(null);
  const sectionRefs = useRef<Map<string, HTMLElement>>(new Map());

  const toggleSection = useCallback((slug: string) => {
    setExpandedSlugs((prev) => {
      const next = new Set(prev);
      if (next.has(slug)) {
        next.delete(slug);
      } else {
        next.add(slug);
      }
      return next;
    });
  }, []);

  useEffect(() => {
    if (!isOpen || !initialSection) return;
    const match = sections.find((s) => s.slug.includes(initialSection));
    if (!match) return;

    setExpandedSlugs((prev) => new Set([...prev, match.slug]));

    const rafId = requestAnimationFrame(() => {
      const el = sectionRefs.current.get(match.slug);
      if (el) {
        el.scrollIntoView({ behavior: scrollBehavior(), block: "start" });
      }
    });
    return () => cancelAnimationFrame(rafId);
  }, [isOpen, initialSection, sections]);

  useEffect(() => {
    if (!isOpen) return;
    const body = bodyRef.current;
    if (!body) return;

    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) {
            const slug = entry.target.getAttribute("data-slug");
            if (slug) setActiveSlug(slug);
          }
        }
      },
      { root: body, rootMargin: "-20% 0px -70% 0px", threshold: 0 }
    );

    for (const el of sectionRefs.current.values()) {
      observer.observe(el);
    }

    return () => observer.disconnect();
  }, [isOpen, sections]);

  const scrollToSection = useCallback((slug: string) => {
    setExpandedSlugs((prev) => new Set([...prev, slug]));
    requestAnimationFrame(() => {
      const el = sectionRefs.current.get(slug);
      if (el) {
        el.scrollIntoView({ behavior: scrollBehavior(), block: "start" });
      }
    });
  }, []);

  return (
    <OverlayShell
      isOpen={isOpen}
      onClose={onClose}
      className="drawer-panel"
      ariaLabel={t("Methodology")}
      title={t("Methodology")}
    >
      <nav className="drawer-nav">
        {sections.map((section) => (
          <button
            key={section.slug}
            className={activeSlug === section.slug ? "active" : ""}
            onClick={() => scrollToSection(section.slug)}
          >
            {section.title.length > 24 ? section.title.slice(0, 22) + "..." : section.title}
          </button>
        ))}
      </nav>

      <div className="drawer-body" ref={bodyRef}>
        {!sections.length ? (
          <p className="muted">{t("Loading methodology…")}</p>
        ) : null}
        {sections.map((section) => {
          const isExpanded = expandedSlugs.has(section.slug);
          return (
            <div
              key={section.slug}
              className={`methodology-section${section.hasExample ? " methodology-example" : ""}`}
              data-slug={section.slug}
              ref={(el) => {
                if (el) sectionRefs.current.set(section.slug, el);
              }}
            >
              <button
                className="section-toggle"
                onClick={() => toggleSection(section.slug)}
                aria-expanded={isExpanded}
              >
                <span className="toggle-icon">{isExpanded ? "−" : "+"}</span>
                <span className="section-title">{section.title}</span>
              </button>

              {!isExpanded && section.summary ? (
                <p className="section-summary">{section.summary}</p>
              ) : null}

              {isExpanded ? (
                <div className="section-content">
                  <ReactMarkdown>{section.body}</ReactMarkdown>
                </div>
              ) : null}
            </div>
          );
        })}
      </div>
    </OverlayShell>
  );
}
