# agent-os

Движок на Rust под Windows, через который любой MCP-агент (Claude Code, Antigravity, Cursor и т.д.) может нормально и быстро управлять ПК — без цикла «сделай скриншот → угадай пиксели → промахнись → повтори».

Вместо этого движок читает нативное дерево Windows UI Automation, выкидывает лишний шум, раздаёт элементам короткие ID (`@e1`, `@e2`, …) и дёргает нативные паттерны (`Invoke`, `Value`, `Toggle`, `Select`, `Scroll`). На Electron-приложениях вроде Discord снимок дерева занимает ~50–75 мс.

## Как это выглядит

Когда агент что-то делает, по краям экрана загорается подсветка с плашкой статуса и появляется отдельный курсор `AI`. Оверлей click-through (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`), системную мышь не ворует (а при фоллбэке на `SendInput` возвращает курсор пользователя обратно).

## Что умеет

- **UI Automation + diff**: `desktop_snapshot` строит компактное дерево окна, `diff_only: true` и `return_diff: true` отдают только изменения между шагами. Поля с `IsPassword` маскируются как `***[REDACTED]***` и защищены от записи.
- **Подхват контекста (`desktop_handoff`)**: фоновый поток держит в RAM последние переключения окон и изменения буфера обмена. Агент одним вызовом видит, в каком окне ты работал, где фокус и что в буфере.
- **Мышь и клавиатура**: клики, двойной клик, удержание ЛКМ / ПКМ / СКМ (`down`, `up`, `hold`), плавный `drag`, ввод Unicode-текста, комбинации, последовательности (`ctrl+t, enter`) и удержание клавиш (`hold_ms`).
- **Окна и буфер**: список окон, `focus`, `minimize`, `maximize`, `restore`, `close`, `move_resize`, запуск приложений/URL (`launch`), чтение/запись буфера обмена.
- **Скриншот (`desktop_screenshot`)**: быстрый Win32 `BitBlt` → PNG (~45–55 мс), отдаётся сразу как MCP `image`-блок, если нужно что-то увидеть глазами (Canvas, видео, проверка верстки).
- **Два транспорта MCP**: `stdio` для локального подключения агентом и `HTTP/SSE` (`/mcp`, `/sse`), если хочется держать один общий демон в фоне.

## Сборка

Нужен Rust (проверено на 1.97, Windows 10/11):

```powershell
git clone https://github.com/1mN1kOo/agent-os.git
cd agent-os
cargo build --release
```

Бинарник соберётся в `target\release\agent-os.exe`.

## Подключение

**Claude Code:**
```powershell
claude mcp add agent-os -- C:\projects\agent-os\target\release\agent-os.exe mcp
```

**Antigravity / Cursor (`mcp_config.json`):**
```json
{
  "mcpServers": {
    "agent-os": {
      "command": "C:\\projects\\agent-os\\target\\release\\agent-os.exe",
      "args": ["mcp"]
    }
  }
}
```

**Режим общего HTTP/SSE-демона:**
```powershell
.\target\release\agent-os.exe serve --host 127.0.0.1 --port 7742
```
Эндпоинты: `http://127.0.0.1:7742/mcp` (Streamable HTTP) и `http://127.0.0.1:7742/sse` (SSE).

## Быстрая проверка из терминала

```powershell
.\target\release\agent-os.exe windows
.\target\release\agent-os.exe snapshot
.\target\release\agent-os.exe overlay --seconds 5
```

## Инструменты MCP

- `desktop_handoff` — активное окно, фокус, буфер обмена, недавняя активность, UI-дерево
- `desktop_windows` — список видимых окон
- `desktop_snapshot` — семантическое дерево UIA (`@e1..@eN`, `filter`, `diff_only`)
- `desktop_act` — `click`, `double_click`, `right_click`, `set_value`, `focus`, `toggle`, `select`, `expand`, `collapse`, `scroll`
- `desktop_cursor` — отдельный курсор агента: `move`, `click`, `double_click`, `down`, `up`, `hold`, `drag` (ЛКМ/ПКМ/СКМ)
- `desktop_hotkey` — комбинации, последовательности и удержание клавиш (`hold_ms`)
- `desktop_type` — ввод Unicode-текста
- `desktop_window` — `focus`, `minimize`, `maximize`, `restore`, `close`, `move_resize`, `launch`
- `desktop_clipboard` — `get` / `set`
- `desktop_wait` — ожидание появления элемента или окна
- `desktop_screenshot` — быстрый PNG-скриншот экрана или окна
- `desktop_overlay` — управление свечением и плашкой статуса
