import { useEffect, useState } from "react";
import { callable, definePlugin } from "@decky/api";
import {
  ButtonItem,
  DropdownItem,
  PanelSection,
  PanelSectionRow,
  ToggleField,
} from "@decky/ui";

interface PlayerSummary {
  name: string;
  slot: number;
  is_host: boolean;
  is_self: boolean;
}

interface SessionState {
  active: boolean;
  phase: string;
  game_title: string | null;
  host_name: string | null;
  players: PlayerSummary[];
  capacity: number;
  audio_muted: boolean;
  fps_overlay: boolean;
  p1_model: string;
  nintendo_abxy: boolean;
  error_message: string | null;
}

const getState = callable<[], SessionState>("get_state");
const setAudioMuted = callable<[muted: boolean], SessionState>("set_audio_muted");
const setFpsOverlay = callable<[enabled: boolean], SessionState>("set_fps_overlay");
const setControllerModel = callable<[slot: string, model: string], SessionState>(
  "set_controller_model"
);
const setNintendoAbxy = callable<[enabled: boolean], SessionState>("set_nintendo_abxy");
const disconnectSession = callable<[], SessionState>("disconnect");

const MODEL_OPTIONS = [
  { data: "joycon-dual", label: "双 Joy-Con" },
  { data: "pro", label: "Pro 手柄" },
  { data: "joycon-left", label: "单边左 L" },
  { data: "joycon-right", label: "单边右 R" },
  { data: "handheld", label: "掌机模式" },
];

function DeckShareQamContent() {
  const [state, setState] = useState<SessionState | null>(null);

  const refresh = async () => {
    try {
      const next = await getState();
      setState(next);
    } catch {
      setState(null);
    }
  };

  useEffect(() => {
    refresh();
    const timer = window.setInterval(refresh, 2000);
    return () => window.clearInterval(timer);
  }, []);

  if (!state || !state.active) {
    return (
      <PanelSection title="游戏分享">
        <PanelSectionRow>
          <div style={{ fontSize: "13px", color: "#8b929a", lineHeight: "1.5" }}>
            当前未在进行游戏分享。启动 DeckShare 进入房间后，可按 ••• 在此实时调节声音、手柄与安全断开。
          </div>
        </PanelSectionRow>
        <PanelSectionRow>
          <ButtonItem layout="below" onClick={refresh}>
            刷新状态
          </ButtonItem>
        </PanelSectionRow>
      </PanelSection>
    );
  }

  return (
    <>
      <PanelSection title={state.game_title || "游戏分享进行中"}>
        <PanelSectionRow>
          <ToggleField
            label="声音输出"
            checked={!state.audio_muted}
            onChange={async (enabled) => {
              setState(await setAudioMuted(!enabled));
            }}
          />
        </PanelSectionRow>

        <PanelSectionRow>
          <ToggleField
            label="帧率显示"
            description="左上角精简状态条"
            checked={state.fps_overlay}
            onChange={async (enabled) => {
              setState(await setFpsOverlay(enabled));
            }}
          />
        </PanelSectionRow>

        <PanelSectionRow>
          <DropdownItem
            label="虚拟手柄类型（P1）"
            rgOptions={MODEL_OPTIONS}
            selectedOption={state.p1_model}
            onChange={async (opt) => {
              setState(await setControllerModel("p1", String(opt.data)));
            }}
          />
        </PanelSectionRow>

        <PanelSectionRow>
          <ToggleField
            label="使用任天堂键位布局"
            description="按任天堂物理位置互换 A/B 与 X/Y"
            checked={state.nintendo_abxy}
            onChange={async (enabled) => {
              setState(await setNintendoAbxy(enabled));
            }}
          />
        </PanelSectionRow>
      </PanelSection>

      {state.players.length > 0 && (
        <PanelSection title={`房间成员 (${state.players.length}/${state.capacity})`}>
          {state.players.map((p) => (
            <PanelSectionRow key={`${p.slot}-${p.name}`}>
              <div style={{ display: "flex", justifyContent: "space-between", width: "100%", fontSize: "14px" }}>
                <span>{p.name}</span>
                <span style={{ color: "#8b929a" }}>
                  {p.is_host ? "房主" : p.is_self ? "本机" : `P${p.slot}`}
                </span>
              </div>
            </PanelSectionRow>
          ))}
        </PanelSection>
      )}

      <PanelSection>
        <PanelSectionRow>
          <ButtonItem
            layout="below"
            onClick={async () => {
              setState(await disconnectSession());
            }}
          >
            退出游戏分享（自动恢复 Wi-Fi）
          </ButtonItem>
        </PanelSectionRow>
      </PanelSection>
    </>
  );
}

export default definePlugin(() => ({
  name: "DeckShare",
  titleView: <div>DeckShare</div>,
  content: <DeckShareQamContent />,
  icon: (
    <svg width="20" height="20" viewBox="0 0 24 24" fill="none">
      <path d="M5 9C9 5.5 15 5.5 19 9" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
      <path d="M8.5 12.5C10.5 10.7 13.5 10.7 15.5 12.5" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
      <rect x="6" y="15.5" width="12" height="5" rx="2" fill="currentColor" />
    </svg>
  ),
  onDismount() {},
}));
