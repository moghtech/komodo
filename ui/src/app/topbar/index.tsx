import {
  ActionIcon,
  AppShell,
  Box,
  Burger,
  Button,
  Center,
  Flex,
  Group,
  Text,
} from "@mantine/core";
import { Link } from "react-router-dom";
import type { SupporterBrand } from "mogh_supporter";
import {
  SupporterBadge,
  SupporterBrandIcon,
  supporterIconHeight,
  ThemeToggle,
  useSupporterBrand,
} from "mogh_ui";
import UserDropdown from "@/app/topbar/user-dropdown";
import TopbarUpdates from "@/app/topbar/updates";
import OmniSearch from "@/app/topbar/omni-search";
import WebsocketStatus from "@/app/topbar/websocket-status";
import { useRead } from "@/lib/hooks";
import { SUPPORTER_APP, SUPPORTER_ROOT_KEYS } from "@/lib/supporter";
import TopbarLink from "./link";
import TopbarAlerts from "./alerts";
import KeyboardShortcuts from "./keyboard-shortcuts";

/** The size of the logo on the home button, in pixels. */
const LOGO_SIZE = 32;

/**
 * What the hover card of the supporter badge says under the thanks,
 * and what the one of "Become a supporter" says. A supporter key
 * unlocks nothing: every feature stays free.
 */
const SUPPORTED_TEXT = "Thank you for supporting Komodo.";
const UNSUPPORTED_TEXT =
  "Komodo is free and open source software. Supporters fund continued development.";

/**
 * The logo of the home button: Komodo's, or in its place the icon of
 * an organization's brand (the branding of its supporter key).
 * Komodo's stays while the brand has no icon.
 */
const HomeLogo = ({
  brand,
  maxWidth,
}: {
  brand: SupporterBrand | null;
  /** The widest the brand's icon is shown. */
  maxWidth?: number | string;
}) => {
  const logo = <img src="/mogh-512x512.png" width={LOGO_SIZE} alt="moghtech" />;
  if (!brand) return logo;
  return (
    <SupporterBrandIcon brand={brand} maxWidth={maxWidth} fallback={logo} />
  );
};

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
  // Room for a brand icon higher than the home button. Without an
  // icon of its own, the brand keeps the app's logo.
  const homeIconHeight =
    (homeBrand?.icon ? supporterIconHeight(homeBrand) : LOGO_SIZE) + 4;
  const homeNameHidden = !!homeBrand?.hideName;
  // Short of room, a brand's name is cut with an ellipsis. KOMODO and
  // an icon standing alone are not: the supporter badge next to them
  // gives way instead.
  const homeShrinks = !!homeBrand && !homeNameHidden;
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

        {homeBrand ? (
          <Button
            variant="subtle"
            renderRoot={(props) => <Link to="/" {...props} />}
            px={2}
            h={Math.max(34, homeIconHeight)}
            style={{ flexShrink: 0 }}
            hiddenFrom="md"
            aria-label={homeBrand.name}
            title={homeBrand.name}
          >
            {/* As wide as the icons on the right leave room for. */}
            <HomeLogo
              brand={homeBrand}
              maxWidth="clamp(32px, calc(100vw - 340px), 110px)"
            />
          </Button>
        ) : (
          <ActionIcon
            variant="subtle"
            renderRoot={(props) => <Link to="/" {...props} />}
            size="lg"
            hiddenFrom="md"
          >
            <HomeLogo brand={null} />
          </ActionIcon>
        )}

        <Button
          variant="subtle"
          renderRoot={(props) => <Link to="/" {...props} />}
          leftSection={
            homeNameHidden ? undefined : <HomeLogo brand={homeBrand} />
          }
          size="lg"
          px={homeNameHidden ? "xs" : undefined}
          h={Math.max(50, homeIconHeight)}
          miw={homeShrinks ? 0 : undefined}
          style={{ flexShrink: homeShrinks ? 1 : 0 }}
          visibleFrom="md"
          aria-label={homeNameHidden ? homeBrand?.name : undefined}
          title={homeNameHidden ? homeBrand?.name : undefined}
        >
          {homeNameHidden ? (
            <HomeLogo brand={homeBrand} />
          ) : homeBrand ? (
            <Text
              fz="h2"
              fw="450"
              truncate
              // In capitals, spaced like KOMODO, when the branding says so.
              tt={homeBrand.uppercaseName ? "uppercase" : undefined}
              lts={homeBrand.uppercaseName ? "0.1rem" : undefined}
            >
              {homeBrand.name}
            </Text>
          ) : (
            <Text fz="h2" fw="450" lts="0.1rem">
              KOMODO
            </Text>
          )}
        </Button>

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
        <OmniSearch />
      </Center>

      {/** RIGHT AREA */}
      <Group
        gap="0"
        wrap="nowrap"
        justify="flex-end"
        miw="max-content"
        flex={{ base: "0 0 auto", lg: "1 1 0" }}
      >
        <Box hiddenFrom="lg">
          <OmniSearch />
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
