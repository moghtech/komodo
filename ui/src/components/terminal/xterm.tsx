import { Box, useComputedColorScheme } from "@mantine/core";
import { useEffect, useMemo, useRef } from "react";
import type { ITheme, Terminal as XTerm } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { useXTerm, UseXTermProps } from "react-xtermjs";
import { TerminalCallbacks } from "komodo_client";

const LIGHT_THEME: ITheme = {
  background: "#EDEEEF",
  foreground: "#000000",
  cursor: "#000000",
  selectionBackground: "#C8D9FA",
  scrollbarSliderBackground: "#D3D3D3",
};

const DARK_THEME: ITheme = {
  background: "#15171B",
  foreground: "#FFFFFF",
  cursor: "#FFFFFF",
  selectionBackground: "#B4BFD6",
  scrollbarSliderBackground: "#232528",
};

/** The private xterm internals holding the scrolling viewport element. */
type XTermInternals = {
  _core?: { viewport?: { _viewportElement?: HTMLDivElement } };
};

export default function Terminal({
  makeWs,
  selected,
  _reconnect,
  _clear,
}: {
  makeWs: (callbacks: TerminalCallbacks) => WebSocket | undefined;
  selected: boolean;
  _reconnect: boolean;
  _clear?: boolean;
}) {
  const currentTheme = useComputedColorScheme();
  const theme = currentTheme === "dark" ? DARK_THEME : LIGHT_THEME;
  const wsRef = useRef<WebSocket | null>(null);
  const fitRef = useRef<FitAddon>(new FitAddon());

  const resize = () => {
    fitRef.current.fit();
    if (term) {
      if (wsRef.current && wsRef.current.readyState === WebSocket.OPEN) {
        const json = JSON.stringify({
          rows: term.rows,
          cols: term.cols,
        });
        const encoded = new TextEncoder().encode(json);
        const buf = new Uint8Array(encoded.length + 1);
        buf.set(encoded);
        buf[encoded.length] = 0xff; // resize postfix
        wsRef.current.send(buf);
      }
      term.focus();
    }
  };

  const onStdin = (data: string) => {
    // This is data user writes to stdin
    if (!wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) return;

    // TextEncoder handles non-ASCII input correctly,
    // charCodeAt would truncate it to garbage bytes.
    const encoded = new TextEncoder().encode(data);
    const buf = new Uint8Array(encoded.length + 1);
    buf.set(encoded);
    buf[encoded.length] = 0x01; // forward data postfix
    wsRef.current.send(buf);
  };

  // Refits (and focuses) the terminal when it is shown / hidden.
  // eslint-disable-next-line react-hooks/exhaustive-deps -- only on show / hide, a new terminal instance is fitted when its websocket opens (on_open)
  useEffect(resize, [selected]);

  const params: UseXTermProps = useMemo(
    () => ({
      options: {
        convertEol: false,
        cursorBlink: true,
        cursorStyle: "block",
        fontFamily: "monospace",
        scrollback: 5000,
        // This is handled in ws on_message handler
        scrollOnUserInput: false,
        theme,
      },
      listeners: {
        onResize: resize,
        onData: onStdin,
      },
      addons: [fitRef.current],
    }),
    // useXTerm registers the listeners once per terminal.
    // eslint-disable-next-line react-hooks/exhaustive-deps -- useXTerm recreates the terminal whenever the options / addons change, so only the theme may change them
    [theme],
  );

  const { instance: term, ref: termRef } = useXTerm(params);

  const viewport = (term as (XTerm & XTermInternals) | null)?._core?.viewport
    ?._viewportElement;

  useEffect(() => {
    if (!term || !viewport) return;

    let delta = 0;
    term.attachCustomWheelEventHandler((e) => {
      e.preventDefault();
      // This is used to make touchpad and mousewheel more similar
      delta += Math.sign(e.deltaY) * Math.sqrt(Math.abs(e.deltaY)) * 20;
      return false;
    });
    const int = setInterval(() => {
      if (Math.abs(delta) < 1) return;
      viewport.scrollTop += delta;
      delta = 0;
    }, 100);
    return () => clearInterval(int);
  }, [term, viewport]);

  useEffect(() => {
    if (!selected || !term) return;

    term.clear();

    let debounce = -1;

    const callbacks: TerminalCallbacks = {
      on_login: () => {
        // console.log("Logged into terminal");
      },
      on_open: resize,
      on_message: (e: MessageEvent<unknown>) => {
        // Core sends errors / exit notices as text frames,
        // the PTY output as binary frames.
        const data =
          typeof e.data === "string"
            ? e.data
            : new Uint8Array(e.data as ArrayBuffer);
        term.write(data, () => {
          if (viewport) {
            viewport.scrollTop = viewport.scrollHeight - viewport.clientHeight;
          }
          clearTimeout(debounce);
          debounce = window.setTimeout(() => {
            if (!viewport) return;
            viewport.scrollTop = viewport.scrollHeight - viewport.clientHeight;
          }, 500);
        });
      },
      on_close: () => {
        term.writeln("\r\n\x1b[33m[connection closed]\x1b[0m");
      },
    };

    const ws = makeWs(callbacks);

    if (!ws) return;

    wsRef.current = ws;

    return () => {
      ws.close();
      wsRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- resize (on_open) is recreated every render, depending on it would reconnect every render. It only closes over term, a dependency
  }, [term, viewport, makeWs, selected, _reconnect]);

  useEffect(() => term?.clear(), [_clear, term]);

  return (
    <Box
      p="md"
      className="bordered-light"
      bdrs="md"
      style={{
        display: selected ? undefined : "none",
      }}
    >
      <Box ref={termRef} h="max(200px, calc(100vh - 320px))" />
    </Box>
  );
}
