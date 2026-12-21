---
title: "통합"
description: "외부 비교 및 병합 도구, 편집기, 터미널을 고르고 Finder와 함께 쓰는 방법을 알아봅니다."
---

Spooky는 Mac의 다른 앱과 함께 동작합니다. 브라우저, 비교 및 병합 앱, 편집기, 터미널, Finder입니다. 이 페이지는 각각을 어디에서 설정하는지 보여 줍니다.

## 통합 페이지 {#integration-page}

:ui[app.name > settings.title] › :ui[settings.integration]에는 설정이 세 가지 있습니다.

### github.com의 링크 {#github-links}

github.com에서 저장소를 데스크탑 앱으로 여는 버튼은 Mac으로 링크를 보냅니다. :ui[settings.github]에서 어느 앱이 그 링크를 받을지 정합니다. 메뉴에는 Mac에서 이런 링크를 열 수 있는 앱이 나옵니다.

Spooky를 선택하면 이런 링크가 복제 대화상자를 엽니다. [저장소 복제하기](/guide/repositories/navigation/#link-clone)를 참고하세요.

### SSH 에이전트 {#ssh-agent}

SSH 에이전트는 잠금이 풀린 키를 바로 쓸 수 있게 보관합니다. Spooky는 SSH로 서버와 원격에 로그인할 때, 그리고 SSH 키로 커밋에 서명할 때 에이전트를 사용합니다.

:ui[settings.sshAgent]에는 선택지가 :ui[settings.sshAgent.system] 하나뿐입니다. Spooky는 다음 순서로 에이전트를 찾습니다.

1. :ui[settings.environment] 페이지에서 직접 추가한 변수의 `SSH_AUTH_SOCK`([이 Mac의 변수](/guide/settings/general/#local-variables) 참고)
2. 로그인 셸의 `SSH_AUTH_SOCK`. 그 페이지에서 로그인 셸 읽기가 켜져 있을 때입니다
3. macOS가 시작해 주는 에이전트

암호 관리자에 딸린 에이전트 같은 다른 에이전트를 쓰려면 :ui[settings.environment] 페이지 또는 로그인 셸에서 `SSH_AUTH_SOCK`을 설정합니다.

에이전트가 실행 중이 아니면 메뉴 옆에 노란색 경고 버튼이 나타납니다. 클릭하면 무엇을 해야 하는지 볼 수 있습니다.

:::note[서버 저장소]
Spooky는 에이전트를 서버로 전달하지 않습니다. 서버의 Git은 그 컴퓨터의 에이전트와 키를 사용합니다.
:::

### 충돌 보고서 {#crash-reports}

지난번에 Spooky가 예기치 않게 종료되었으면 다음에 실행할 때 충돌을 보고할지 묻습니다. :ui[settings.crashReports.always]를 선택하면 묻지 않고 바로 이슈 페이지를 엽니다. 처음에는 꺼져 있습니다.

보고서에 들어가는 내용은 [충돌 보고서](/reference/data-privacy/#crash-reports)를 참고하세요.

## 도구 막대 버튼 {#toolbar-buttons}

도구 막대 버튼은 직접 작성한 스크립트를 클릭 한 번으로 실행합니다. :ui[app.name > settings.title > settings.toolbar]에 만든 버튼이 나열됩니다.

::screenshot[설정 윈도우의 도구 막대 페이지. 표에는 스테이징에 배포, 테스트 실행, Diff 레이아웃 전환이 있고, 각각 아이콘과 스크립트의 첫 줄이 표시됩니다. 표 아래에 추가 버튼과 제거 버튼이 있고, 오른쪽에 편집… 버튼이 있습니다.]{name="settings-toolbar-buttons" frame="window"}

- 버튼을 만들려면 추가 버튼을 클릭합니다. 아이콘을 고르고, 이름을 붙이고, 스크립트를 입력합니다.
- 버튼을 바꾸려면 이중 클릭하거나, 선택한 다음 :ui[toolbarButtons.edit]을 클릭합니다.
- 버튼을 삭제하려면 선택한 다음 제거 버튼을 클릭합니다. 모든 윈도우의 도구 막대에서 사라집니다.

::screenshot[스테이징에 배포 버튼의 도구 막대 버튼 편집 대화상자. 아이콘은 종이비행기입니다. 스크립트는 make deploy를 실행한 다음, 성공하면 spooky notify를, 실패하면 spooky dialog를 호출합니다. 버튼은 취소와 저장입니다.]{name="settings-toolbar-buttons-edit" frame="dialog"}

버튼을 도구 막대에 놓으려면 :ui[menu.view > menu.customizeToolbar]를 선택하고 원하는 위치로 드래그합니다. 이름이 너무 길면 도구 막대에서는 뒷부분이 잘리고 “…”가 붙습니다. 버튼에 포인터를 올려 두면 전체 이름이 표시됩니다.

버튼을 클릭하면 다음과 같이 실행됩니다.

- 스크립트는 이 Mac의 저장소 폴더에서 실행됩니다.
- zsh로 실행됩니다. 첫 줄이 `#!`로 시작하면 그 줄이 고른 프로그램으로 실행됩니다. 예를 들면 `#!/usr/bin/env python3`입니다. 이미 있는 스크립트 파일을 실행하려면 `sh ~/bin/deploy.sh`처럼 그 파일을 실행하는 명령을 입력합니다.
- 이 Mac의 Git과 같은 변수를 받습니다. [이 Mac의 변수](/guide/settings/general/#local-variables)를 참고하세요.
- 성공하면 스크립트가 Spooky에 표시를 요청하지 않는 한 아무것도 표시되지 않습니다. 실패하면 Spooky가 스크립트의 출력과 종료 상태를 보여 줍니다.

스크립트는 저장소와 현재 윈도우에 관한 다음 변수도 받습니다. 값이 없는 변수는 설정되지 않습니다.

| 변수 | 값 |
|---|---|
| `SPOOKY_REPOSITORY_PATH` | 저장소 폴더입니다. 서버 저장소는 서버에서의 경로입니다. |
| `SPOOKY_REPOSITORY_NAME` | 그 폴더의 이름 |
| `SPOOKY_SSH_HOST` | 서버 저장소의 호스트 별칭 |
| `SPOOKY_BRANCH` | 현재 브랜치입니다. HEAD가 분리되어 있으면 설정되지 않습니다. |
| `SPOOKY_HEAD` | HEAD가 가리키는 커밋의 전체 해시 |
| `SPOOKY_UPSTREAM` | 현재 브랜치의 업스트림입니다. 예를 들면 `origin/main`입니다. |
| `SPOOKY_REMOTE` | 업스트림이 있는 원격입니다. 원격에 업스트림이 없으면 `origin`입니다. |
| `SPOOKY_REMOTE_URL` | 그 원격의 가져오기 URL |
| `SPOOKY_DIFF_VIEW` | 현재 Diff 보기: `unified` 또는 `side-by-side` |
| `SPOOKY_SIDEBAR_MODE` | 일반 레이아웃의 사이드바 표시 방식: `fixed` 또는 `floating` |
| `SPOOKY_SIDEBAR_VISIBLE` | 현재 윈도우의 사이드바 표시 여부: `1` 또는 `0` |

스크립트는 `spooky` 명령으로 알림이나 대화상자를 띄우거나, Diff 보기와 사이드바를 제어할 수도 있습니다.

| 명령 | 하는 일 |
|---|---|
| `spooky notify <제목> [<본문>]` | Spooky가 알림을 보냅니다. [시스템 알림](/guide/advanced/queue-activity/#notifications)을 참고하세요. |
| `spooky dialog <제목> [<설명>] [<내용>]` | 저장소 윈도우에 대화상자가 열립니다. 내용은 :ui[toolbarButtons.dialog.details]에 표시되며, 스크롤하거나 복사할 수 있습니다. |
| `spooky diff-view <unified\|side-by-side\|toggle>` | 모든 저장소 창에서 Diff 보기를 :ui[diff.view.unified] 또는 :ui[diff.view.sideBySide]로 전환하거나, `toggle`로 두 보기 사이를 오갑니다. [한 열과 두 열](/guide/work/diff/#views)을 참고하세요. |
| `spooky sidebar <fixed\|floating\|toggle\|show\|hide\|toggle-visibility>` | 모든 저장소 창에서 일반 레이아웃의 사이드바 방식(`fixed`, `floating`, `toggle`)을 전환하거나, `show`, `hide`, `toggle-visibility`로 현재 창의 사이드바를 표시하거나 가립니다. [사이드바 표시 방식](/guide/repositories/navigation/#sidebar-presentation)을 참고하세요. |

- `notify`와 `dialog`의 각 항목은 따옴표로 감쌉니다. 설명 없이 내용만 보여 주려면 `spooky dialog "완료" "" "$log"`처럼 설명을 비워 둡니다.
- Spooky가 명령을 처리하는 동안에도 스크립트는 계속 실행됩니다.
- 위의 변수와 마찬가지로, 이 명령은 스크립트와 그 스크립트가 실행한 프로그램에서만 쓸 수 있습니다. 터미널에서 실행하면 “command not found”가 표시됩니다.
- 다른 언어로 작성한 스크립트에서도 실행할 수 있습니다. 예를 들어 Python에서는 `subprocess.run(["spooky", "notify", "완료"])`입니다.
- 사용법이 틀리면 올바른 사용법을 출력하고 상태 2로 종료합니다.

예를 들어 다음 스크립트는 배포한 다음 결과를 알려 줍니다.

```sh
if make deploy > deploy.log 2>&1; then
  spooky notify "배포 완료" "$SPOOKY_BRANCH 브랜치를 스테이징에 배포했습니다"
else
  spooky dialog "배포 실패" "make deploy가 오류로 멈췄습니다." "$(cat deploy.log)"
fi
```

::screenshot[배포에 실패했을 때 스크립트가 여는 대화상자로, Spooky 아이콘이 있습니다. 제목은 배포 실패, 설명은 make deploy가 오류로 멈췄습니다이고, 세부 정보에 배포 로그가 표시됩니다. 버튼은 닫기 하나뿐입니다.]{name="settings-toolbar-buttons-result" frame="dialog"}

버튼 하나로 “두 열 Diff + 숨긴 플로팅 사이드바”와 “한 열 Diff + 표시한 고정 사이드바” 사이를 오갈 수도 있습니다.

```sh
if [ "$SPOOKY_DIFF_VIEW" = "side-by-side" ]; then
  spooky diff-view unified
  spooky sidebar fixed
  spooky sidebar show
else
  spooky diff-view side-by-side
  spooky sidebar floating
  spooky sidebar hide
fi
```

::screenshot[Diff 레이아웃 전환 버튼의 도구 막대 버튼 편집 대화상자. 아이콘은 좌우 분할입니다. 스크립트는 SPOOKY_DIFF_VIEW를 확인해 한 열 Diff와 표시한 고정 사이드바, 두 열 Diff와 숨긴 플로팅 사이드바 사이를 전환합니다. 버튼은 취소와 저장입니다.]{name="settings-toolbar-buttons-layout" frame="dialog"}

현재 상태를 확인하지 않고 Diff 보기와 사이드바 표시 방식만 바로 뒤집으려면 `toggle` 두 줄이면 됩니다.

```sh
spooky diff-view toggle
spooky sidebar toggle
```

:::note[서버 저장소]
이때도 스크립트는 이 Mac의 홈 폴더에서 실행됩니다. 서버에서 명령을 실행하려면 위의 변수와 함께 ssh를 사용합니다. 예를 들면 다음과 같습니다.

```sh
ssh "$SPOOKY_SSH_HOST" "cd '$SPOOKY_REPOSITORY_PATH' && make deploy"
```
:::

## 비교 및 병합 도구 {#diff-merge-tools}

도구는 :ui[settings.gitConfig] 페이지에서 설정합니다.

| 설정 | 하는 일 |
|---|---|
| :ui[externalTool.diffTool] | 파일을 비교하는 앱입니다. 처음에는 :ui[externalTool.noneSelected]입니다. |
| :ui[externalTool.directoryDiff] | 파일 여러 개를 비교할 때 한 윈도우에서 두 폴더로 엽니다. Kaleidoscope만 지원합니다. 다른 앱은 파일을 하나씩 엽니다. 처음에는 켜져 있습니다. |
| :ui[externalTool.mergeTool] | 충돌을 해결하는 앱입니다. 처음에는 :ui[externalTool.noneSelected]입니다. |
| :ui[externalTool.keepBackups] | 병합 전의 파일을 이름 끝에 `.orig`를 붙여 옆에 남깁니다. 처음에는 꺼져 있습니다. |

Spooky는 다음 앱과 함께 동작합니다.

| 앱 | 비교 | 병합 |
|---|---|---|
| Araxis Merge | 예 | 예 |
| BBEdit | 예 | 아니요 |
| Beyond Compare | 예 | 예 |
| DeltaWalker | 예 | 예 |
| FileMerge | 예 | 예 |
| Kaleidoscope | 예 | 예 |
| P4Merge | 예 | 예 |
| TextMate | 예 | 아니요 |
| Visual Studio Code | 예 | 예 |

메뉴에는 설치되지 않은 앱도 나오지만 선택할 수는 없습니다. 도구를 고르기 전에 사용하면 Spooky가 어느 앱을 쓸지 묻습니다.

사용 방법은 [다른 앱에서 비교하기](/guide/work/diff/#external)와 [다른 앱에서 병합하기](/guide/work/conflicts/#merge-tool)를 참고하세요.

## 편집기 {#editors}

Spooky에는 편집기 설정이 따로 없습니다. 파일을 다른 앱에서 열려면 작업 사본에서 오른쪽 클릭하고 :ui[files.open] 또는 :ui[files.openWith]를 선택합니다. :ui[files.openWith] 하위 메뉴에는 그 파일을 열 수 있는 앱이 나오고, 기본 앱이 맨 앞에 있습니다. 같은 하위 메뉴가 커밋의 파일 트리와 충돌 마법사에도 있습니다.

서버 저장소에서 Visual Studio Code, Visual Studio Code Insiders, Cursor는 Remote SSH 확장 프로그램이 설치되어 있으면 서버의 파일을 직접 엽니다. 다른 앱은 사본을 받습니다. 저장하면 Spooky가 변경 내용을 서버에 다시 씁니다. [터미널과 다른 앱](/guide/server/local-location/#terminal)을 참고하세요.

## 터미널 {#terminal}

:ui[settings.general] 페이지의 :ui[settings.terminal]에서 :ui[action.openTerminal]에 쓸 앱을 고릅니다. Spooky는 터미널, iTerm, Warp, Ghostty, WezTerm, Otty, Rex와 함께 동작합니다. 메뉴에는 설치된 앱과 추가한 기타 터미널이 나옵니다. 처음에는 터미널을 사용합니다.

::screenshot[Spooky 설정의 일반 페이지에서 터미널로 Rex를 선택한 모습.]{name="settings-terminal" frame="closeup"}

:ui[action.openTerminal]는 다음 위치에 있습니다.

- :ui[menu.file] 메뉴
- 도구 막대의 :ui[toolbar.terminal]
- 사이드바에 있는 작업 사본의 메뉴
- 작업 사본 파일 목록에 있는 파일이나 폴더의 메뉴. 터미널이 그 폴더에서, 또는 파일이 들어 있는 폴더에서 열립니다.
- 저장소 윈도우에 있는 저장소의 메뉴와 최근 복제한 항목의 메뉴
- 사이드바에 있는 작업 트리의 메뉴
- [빠른 동작](/guide/repositories/navigation/#quick-actions)

로컬 저장소에서는 터미널이 이 Mac의 폴더에서 열립니다. 서버 저장소에서는 SSH로 로그인해 서버의 폴더로 이동합니다. [터미널과 다른 앱](/guide/server/local-location/#terminal)을 참고하세요.

[Rex](https://www.superlogical.com/rex)를 선택하면 이 Mac의 폴더가 Rex 탭에서 열립니다. 서버 저장소의 경우 Rex에서 새 로컬 세션을 만들고 기존 호스트 별칭으로 SSH 연결을 엽니다. 서버 저장소를 열려면 Rex 0.1.0-preview.28 이상이 필요합니다.

Spooky가 터미널이나 iTerm을 처음 열거나 Rex에서 서버 저장소를 처음 열 때 macOS가 자동화 권한을 요청합니다. 허용하지 않으면 Spooky가 :ui[error.terminal]을 표시합니다. 나중에 허용하려면 **Apple 메뉴 › 시스템 설정 › 개인정보 보호 및 보안 › 자동화**로 이동해 Spooky 아래의 앱을 켭니다.

### 기타 터미널 {#other-terminal}

목록에 없는 터미널을 쓰려면 메뉴에서 :ui[settings.terminal.other]를 선택합니다. :ui[customTerminal.application] 메뉴에서 :ui[customTerminal.choose]을 선택해 앱을 고른 다음, 로컬 저장소와 서버 저장소 각각에 대해 Spooky가 앱을 여는 방식을 고릅니다.

| 방식 | 하는 일 |
|---|---|
| :ui[customTerminal.method.openDirectory] | 폴더를 앱에 넘깁니다. 앱 아이콘에 폴더를 놓는 것과 같습니다. 로컬 저장소에서만 쓸 수 있습니다. |
| :ui[customTerminal.method.runProgram] | 입력한 인수로 프로그램을 실행합니다. 앱을 고르면 프로그램에 그 앱의 실행 파일이 채워집니다. |
| :ui[customTerminal.method.launchOnly] | 앱만 엽니다. |

인수의 `{directory}`는 이 Mac의 폴더로, `{command}`는 서버에 로그인해 폴더로 이동하는 SSH 명령으로 바뀝니다. 공백이나 따옴표가 들어 있어도 각각 하나의 완전한 인수로 전달되므로 따옴표로 감싸지 않아도 됩니다. 인수는 공백으로 나뉩니다. 하나의 인수 안에 공백을 넣으려면 작은따옴표나 큰따옴표로 감쌉니다.

예를 들어 Alacritty는 양쪽 모두 :ui[customTerminal.method.runProgram]을 선택합니다.

- :ui[customTerminal.local] `--working-directory {directory}`
- :ui[customTerminal.remote] `-e /bin/sh -c {command}`

::screenshot[Alacritty로 설정한 기타 터미널 대화상자. 로컬 저장소와 서버 저장소 모두 프로그램 실행을 선택했고, 실행 프로그램은 Alacritty.app 안의 실행 파일, 인수는 각각 `--working-directory {directory}`와 `-e /bin/sh -c {command}`입니다. 버튼은 취소와 저장입니다.]{name="settings-terminal-other" frame="dialog"}

:ui[customTerminal.method.launchOnly]를 고르면 :ui[action.openTerminal]이 먼저 폴더 경로(서버 저장소는 SSH 명령)와 복사 버튼을 보여 줍니다. 거기서 터미널을 열고 붙여넣습니다.

Spooky는 기타 터미널을 하나만 저장합니다. 바꾸려면 :ui[settings.terminal.other]를 다시 선택합니다.

## Finder {#finder}

- **폴더 보기**: :ui[action.revealFinder]는 저장소 폴더나 파일을 Finder에 표시합니다. 서버 저장소에서는 이 Mac의 위치가 필요합니다. [Finder에서 보기](/guide/server/local-location/#show-in-finder)를 참고하세요.
- **저장소 추가하기**: Finder에서 저장소 폴더를 저장소 윈도우로 드래그합니다. [저장소 추가하기](/guide/repositories/manager/#add)를 참고하세요.
- **Dock**: Spooky 아이콘에 폴더를 놓으면 그 폴더가 들어 있는 저장소가 열립니다. 아이콘을 오른쪽 클릭하면 서버 저장소를 포함한 최근 저장소를 선택할 수 있습니다. [최근 저장소와 Dock](/guide/repositories/navigation/#recent)을 참고하세요.
- **테마**: Finder에서 `.spookytheme` 파일을 열면 테마가 추가됩니다. [테마 공유하기](/guide/settings/appearance/#share-themes)를 참고하세요.

## 함께 보기

- [일반, 업데이트, 환경](/guide/settings/general/)
- [사용자 프로필과 Git 구성](/guide/settings/identity/)
- [이 Mac의 위치](/guide/server/local-location/)
- [SSH 준비하기](/guide/server/prepare-ssh/)
