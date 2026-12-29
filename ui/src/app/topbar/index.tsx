import { AppShell, Box, Burger, Center, Flex, Group } from "@mantine/core";
import {
  SupporterBadge,
  SupporterHomeButton,
  ThemeToggle,
  useSupporterBrand,
} from "mogh_ui";
import UserDropdown from "@/app/topbar/user-dropdown";
import TopbarUpdates from "@/app/topbar/updates";
import OmniSearch, {
  OmniSearchButton,
  OmniSearchIcon,
} from "@/app/topbar/omni-search";
import WebsocketStatus from "@/app/topbar/websocket-status";
import { useRead } from "@/lib/hooks";
import { SUPPORTER_APP, SUPPORTER_ROOT_KEYS } from "@/lib/supporter";
import TopbarLink from "./link";
import TopbarAlerts from "./alerts";
import KeyboardShortcuts from "./keyboard-shortcuts";

/** Komodo's logo on the home button. */
const LOGO = <img src="/mogh-512x512.png" width={32} alt="moghtech" />;

/**
 * What the hover card of the supporter badge says under the thanks,
 * and what the one of "Become a supporter" says. A supporter key
 * unlocks nothing: every feature stays free.
 */
const SUPPORTED_TEXT = "Thank you for supporting Komodo.";
const UNSUPPORTED_TEXT =
  "Komodo is free and open source software. Supporters fund continued development.";

const Topbar = ({
  opened,
  toggle,
}: {
  opened: boolean;
  toggle: () => void;
}) => {
  const version = useRead("GetVersion", {}, { refetchInterval: 30_000 }).data
    ?.version;
  // The supporter key in use, verified in the browser once per page
  // load against the date of this build, and the branding of an
  // organization's key: its icon on the badge, or its icon and name
  // in place of the KOMODO home button (`homeBrand`). An icon which
  // includes the name shows alone (`hideName`).
  const { supporter, branding, homeBrand } = useSupporterBrand({
    app: SUPPORTER_APP,
    releaseDate: __RELEASE_DATE__,
    rootKeys: SUPPORTER_ROOT_KEYS,
  });
  return (
    <AppShell.Header
      // With the search in the middle (lg), the two sides share the
      // room next to it equally, which centers it. A right side which
      // needs more than its share (the supporter badge, a long
      // username) takes it from the left, and the search moves over
      // instead of being covered. Without it, the left side has all
      // the room the right side leaves.
      renderRoot={(props) => <Flex align="center" gap="md" {...props} />}
      style={(theme) => ({
        borderColor: theme.colors["accent-border"][1],
      })}
      bg="accent.1"
      pl="1.3rem"
      pr="2rem"
      py="0rem"
    >
      {/** LEFT AREA */}
      <Group gap="xs" wrap="nowrap" miw={0} flex="1 1 0">
        <Burger opened={opened} onClick={toggle} hiddenFrom="sm" size="sm" />

        {/* The logo (or the brand's icon) alone on small screens. */}
        <SupporterHomeButton
          compact
          brand={homeBrand}
          wordmark="KOMODO"
          logo={LOGO}
          hiddenFrom="md"
        />
        <SupporterHomeButton
          brand={homeBrand}
          wordmark="KOMODO"
          logo={LOGO}
          visibleFrom="md"
        />

        <SupporterBadge
          ml="6px"
          supporter={supporter}
          branding={branding}
          supportedText={SUPPORTED_TEXT}
          unsupportedText={UNSUPPORTED_TEXT}
          visibleFrom="sm"
        />
      </Group>

      {/** OMNI SEARCH */}
      <Center visibleFrom="lg">
        <OmniSearchButton />
      </Center>
      {/* The search modal, opened by either button. */}
      <OmniSearch />

      {/** RIGHT AREA */}
      <Group
        gap="0"
        wrap="nowrap"
        justify="flex-end"
        miw="max-content"
        flex={{ base: "0 0 auto", lg: "1 1 0" }}
      >
        <Box hiddenFrom="lg">
          <OmniSearchIcon />
        </Box>
        <TopbarLink to="/docs">API</TopbarLink>
        <TopbarLink to="https://komo.do/docs/intro">Docs</TopbarLink>
        {version && (
          <TopbarLink to="https://github.com/moghtech/komodo/releases">
            v{version}
          </TopbarLink>
        )}
        <KeyboardShortcuts />
        <WebsocketStatus />
        <TopbarAlerts />
        <TopbarUpdates />
        <ThemeToggle />
        <UserDropdown />
      </Group>
    </AppShell.Header>
  );
};

export default Topbar;
