import ComponentTypes from "@theme-original/NavbarItem/ComponentTypes";
import SupporterBadge from "@site/src/components/SupporterBadge";

/** The theme's navbar item types, and the docsite's own. Docusaurus
 * accepts custom types in the config by their `custom-` prefix. */
export default {
  ...ComponentTypes,
  "custom-supporterBadge": SupporterBadge,
};
