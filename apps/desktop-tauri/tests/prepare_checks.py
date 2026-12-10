"""Prepare isolated Tauri verification roots with optional synthetic meetings."""

import argparse
import json
from pathlib import Path
from shutil import copyfileobj


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--data-root", type=Path, required=True)
    model = parser.add_mutually_exclusive_group(required=True)
    model.add_argument("--model-store", type=Path)
    model.add_argument("--model-settings", type=Path)
    parser.add_argument("--seed-meeting", action="store_true")
    args = parser.parse_args()
    data = args.data_root / "data"
    data.mkdir(parents=True, exist_ok=True)
    settings = {
        "meeting-settings.json": {"automatic_summary": False},
        "caption-settings.json": {
            "enabled": False,
            "display_mode": "original",
            "target_language": "zh",
        },
        "meeting-appearance.json": {"mode": "light", "close_to_tray": False},
    }
    if args.model_settings is None:
        settings["model-settings.json"] = {
            "selected_model": "qwen-0.6b",
            "source": "huggingface",
            "directory": str(args.model_store.resolve()),
            "device": "vulkan",
        }
    for name, value in settings.items():
        with (data / name).open("x", encoding="utf-8") as stream:
            json.dump(value, stream, ensure_ascii=False, indent=2)
    if args.model_settings is not None:
        with (
            args.model_settings.open("rb") as source,
            (data / "model-settings.json").open("xb") as dest,
        ):
            copyfileobj(source, dest)
    if args.seed_meeting:
        from livecaptions_meetings.store import MeetingStore

        meeting = MeetingStore.create(data / "meetings", "Tauri 场景 · 公开生成样例")
        meeting.append("fixture-1", 0, 12, "这是一份由检查脚本生成的演示记录，不包含真实会议内容。")
        meeting.append("fixture-2", 12, 26, "截图场景保持停止状态，不打开采集设备，也不播放音频。")
        meeting.save_summary(
            meeting.entries(),
            "## 检查要点\n\n- 中文和时间戳。\n- 公式：$E=mc^2$。\n",
            "offline-fixture",
        )
        meeting.set_status("ended", ended=True)
        meeting.close()


if __name__ == "__main__":
    main()
