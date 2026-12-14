import {
  ActionIcon,
  Box,
  ScrollArea,
  ScrollAreaProps,
  Text,
} from "@mantine/core";
import { useEffect, useRef, useState, useMemo } from "react";
import { ChevronsDown } from "lucide-react";
import { logLineToHtml } from "@/lib/log-html";
import { useTranslation } from "react-i18next";

export interface LogViewerProps extends ScrollAreaProps {
  log: string | undefined;
  autoScroll?: boolean;
}

export default function LogViewer({
  log,
  autoScroll = true,
  h = "max(200px, calc(100vh - 320px))",
  ...props
}: LogViewerProps) {
  const { t } = useTranslation("common");
  const viewportRef = useRef<HTMLDivElement>(null);
  const [isAtBottom, setIsAtBottom] = useState(true);

  // Split log into lines and memoize
  const lines = useMemo(() => {
    return log ? log.split("\n") : undefined;
  }, [log]);

  // Auto-scroll to bottom when new content arrives
  useEffect(() => {
    if (autoScroll && isAtBottom && viewportRef.current) {
      const viewport = viewportRef.current;
      viewport.scrollTop = viewport.scrollHeight;
    }
  }, [log, autoScroll, isAtBottom]);

  // Track if user is at bottom
  const handleScroll = () => {
    if (!viewportRef.current) return;
    const target = viewportRef.current;
    const threshold = 50; // pixels from bottom
    const atBottom =
      target.scrollHeight - target.scrollTop - target.clientHeight < threshold;
    setIsAtBottom(atBottom);
  };

  // Scroll to bottom manually
  const scrollToBottom = () => {
    if (viewportRef.current) {
      viewportRef.current.scrollTop = viewportRef.current.scrollHeight;
      setIsAtBottom(true);
    }
  };

  return (
    <ScrollArea
      h={h}
      viewportRef={viewportRef}
      onScrollPositionChange={handleScroll}
      onScroll={handleScroll}
      bg="accent.0"
      className="bordered-light"
      pos="relative"
      {...props}
    >
      <Box
        component="pre"
        p="md"
        m={0}
        mb="calc(50vh - 125px)"
        ff="monospace"
        fz="0.85rem"
        lh={1.5}
        style={{
          whiteSpace: "pre-wrap",
          wordBreak: "break-all",
        }}
      >
        {lines?.map((line, index) => (
          <Box
            key={index}
            component="div"
            style={{
              contentVisibility: "auto",
              containIntrinsicSize: "auto 1.5em",
            }}
            dangerouslySetInnerHTML={{
              // Escaped text and ANSI color spans only, also when
              // the line is too long to convert.
              __html: logLineToHtml(line) || "&nbsp;",
            }}
          />
        ))}
        {!(lines?.length ?? 0) && <Text>{t("noLog")}</Text>}
      </Box>
      <ActionIcon
        onClick={scrollToBottom}
        title={t("scrollToBottom")}
        size="lg"
        pos="absolute"
        top={12}
        right={12}
      >
        <ChevronsDown size="1.3rem" />
      </ActionIcon>
    </ScrollArea>
  );
}
