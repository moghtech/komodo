import { useId } from "react";
import clsx from "clsx";
import useBaseUrl from "@docusaurus/useBaseUrl";
import styles from "./styles.module.css";

/** The hover card's words: an offer to support Komodo, with the
 * Komodo topbar's text for it. */
const OFFER = "Become a supporter";
const OFFER_TEXT =
  "Komodo is free and open source software. Supporters fund continued development.";

export interface SupporterBadgeProps {
  /** The supporter's name. */
  label: string;
  /** The supporter's icon: a path under `static/`, or a url. */
  logo: string;
  /** Where a click on the badge leads, in a new tab. */
  href: string;
  /** Set by the navbar when the item renders in the mobile sidebar. */
  mobile?: boolean;
  /** Set by the navbar's mobile sidebar to close it. */
  onClick?: () => void;
}

/**
 * The navbar item type `custom-supporterBadge`: a supporter badge
 * like the Komodo topbar's for an organization's key (mogh_ui
 * `SupporterBadge`). It shows the icon and the name, and has a hover
 * card inviting readers to become supporters. The name truncates when
 * the navbar runs short of room. In the mobile sidebar it is a menu
 * link with the icon.
 */
export default function SupporterBadge({
  label,
  logo,
  href,
  mobile,
  onClick,
}: SupporterBadgeProps) {
  const src = useBaseUrl(logo);
  const cardId = useId();
  // The name follows, so the icon needs no text of its own. The size
  // attributes hold a square's room until the image loads.
  const icon = (
    <img className={styles.icon} src={src} alt="" width={20} height={20} />
  );
  if (mobile) {
    return (
      <li className="menu__list-item">
        <a
          className={clsx("menu__link", styles.menuLink)}
          href={href}
          target="_blank"
          rel="noopener noreferrer"
          onClick={onClick}
        >
          {icon}
          {label}
        </a>
      </li>
    );
  }
  return (
    <div className={clsx("navbar__item", styles.item)}>
      <a
        className={styles.badge}
        href={href}
        target="_blank"
        rel="noopener noreferrer"
        aria-label={`${label}, supporter`}
        aria-describedby={cardId}
        onClick={onClick}
      >
        {icon}
        <span className={styles.name}>{label}</span>
      </a>
      <div id={cardId} role="tooltip" className={styles.card}>
        <div>{OFFER}</div>
        <div className={styles.cardText}>{OFFER_TEXT}</div>
      </div>
    </div>
  );
}
