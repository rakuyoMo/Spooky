---
title: "풀 리퀘스트와 머지 리퀘스트"
description: "GitHub의 풀 리퀘스트와 GitLab의 머지 리퀘스트를 나열하고, 만들고, 토론하고, 체크아웃하고, 병합하고, 닫습니다."
---

Spooky는 저장소의 원격에 있는 GitHub 풀 리퀘스트와 GitLab 머지 리퀘스트를 보여 줍니다. 개별 저장소 윈도우를 벗어나지 않고 읽고, 토론하고, CI/CD 상태를 확인하고, 체크아웃하고, 병합하고, 새로 만들 수 있습니다.

원격의 [호스팅 계정](/guide/hosting/accounts/)이 필요합니다. 원격이 GitLab에 있으면 사이드바, 메뉴, 대화상자에 풀 리퀘스트 대신 머지 리퀘스트라고 표시됩니다.

::screenshot[원격이 GitLab에 있는 저장소의 머지 리퀘스트 보기. 목록에 열린 리퀘스트, 초안, 병합된 리퀘스트, 닫힌 리퀘스트가 있습니다. 각 행에는 제목 앞에 상태 아이콘이 있고, 그 아래에 번호, 작성자, 날짜, 브랜치, 레이블이 있으며, 오른쪽에 CI/CD 상태 아이콘이 있습니다. Add a units toggle이 선택되어 있고, 오른쪽에 그 대화가 있습니다. 추가 버튼이 붙은 레이블, 설명, 커밋 하나, 댓글 세 개가 보입니다.]{name="hosting-requests" frame="window" markers="29.6,9 39,9 20.3,46.8 43.5,40 74.2,9"}

1. 목록에 리퀘스트를 표시하는 원격
2. 필터 버튼. :ui[pullRequests.filter.open]과 :ui[pullRequests.filter.all] 사이를 전환합니다.
3. 리퀘스트의 상태 아이콘
4. CI/CD 상태 아이콘
5. 선택한 리퀘스트의 보기. [리퀘스트 읽기](#details)를 참고하세요.

## 목록 열기 {#list}

사이드바에서 :ui[pr.title]를 클릭하거나 :ui[menu.view > pr.show.menu](<kbd>⌘4</kbd>)를 선택합니다.

목록 맨 위의 메뉴에서 원격을 선택합니다. 각 행에는 다음이 표시됩니다.

- 상태 아이콘과 제목. 아이콘은 열려 있는 리퀘스트가 초록색, 초안이 회색, 닫힌 리퀘스트가 빨간색, 병합된 리퀘스트가 보라색입니다. 포인터를 올려 두면 상태 이름이 표시됩니다.
- 번호, 작성자, 열린 때
- 소스 브랜치와 병합될 브랜치. 포크에서 온 리퀘스트는 소스 브랜치에 프로젝트가 함께 표시됩니다.
- 레이블. 레이블마다 제 색으로 표시됩니다. 포인터를 올려 두면 설명이 표시됩니다. 한 줄에 들어가지 않는 레이블은 표시되지 않습니다.
- 열린 리퀘스트에 병합 충돌이 있으면 오른쪽에 경고 아이콘이 표시됩니다. [CI/CD 상태](#checks)가 있으면 그 옆에 상태 아이콘이 함께 표시됩니다.

맨 아래까지 스크롤하면 더 로드합니다. 목록을 다시 읽으려면 :ui[action.refresh]을 클릭하거나 <kbd>⌘R</kbd>을 누릅니다.

목록에는 처음에 열려 있는 리퀘스트만 나옵니다. 닫히거나 병합된 리퀘스트도 보려면 목록 맨 위의 필터 버튼을 클릭하고 :ui[pullRequests.filter.all]를 선택합니다. 닫히거나 병합된 리퀘스트는 병합하거나 닫을 수 없습니다. 다음에 윈도우를 열면 목록은 다시 :ui[pullRequests.filter.open]으로 돌아갑니다.

목록을 로드할 수 없으면 이유가 표시됩니다. 이미 로드한 리퀘스트는 아래에 그대로 남습니다. 계정의 토큰이 거부되었거나 범위가 부족하면 바로 거기에서 :ui[accounts.reauthenticate]을 클릭할 수 있습니다.

목록이 어느 계정을 써야 할지 알 수 없으면 [원격이 사용하는 계정](/guide/hosting/accounts/#remotes)을 참고하세요.

## 리퀘스트 읽기 {#details}

리퀘스트를 선택하면 오른쪽에 표시됩니다. 열린 리퀘스트는 맨 위에 병합 충돌 여부가 표시됩니다. 맨 위에서 네 가지 보기를 전환합니다.

- :ui[pullRequests.conversation]: 제목과 상태, 레이블, 설명, 댓글, 활동 내역, 그리고 날짜별로 묶어 오래된 것부터 나열한 커밋입니다.
- :ui[pullRequests.commits]: 리퀘스트의 커밋입니다. 커밋을 클릭하면 선택되고, 이중 클릭하면 열립니다. 위의 막대에 기여자와 커밋 수가 나옵니다.
- :ui[pullRequests.changeset]: 리퀘스트가 바꾸는 내용이며, 소스 브랜치가 갈라진 지점과 비교합니다.
- :ui[pullRequests.checks]: 리퀘스트의 검사 또는 파이프라인의 작업입니다. [CI/CD 상태](#checks)를 참고하십시오.

세부사항 맨 위의 번호 옆 버튼을 클릭하면 기본 브라우저에서 리퀘스트를 열거나 웹 링크를 복사할 수 있습니다. 목록의 리퀘스트나 대화의 머리 부분을 오른쪽 클릭해 :ui[pullRequests.openInBrowser]나 :ui[pullRequests.copyURL]를 선택할 수도 있습니다.

:ui[pullRequests.changeset]의 파일은 [두 리비전을 비교할](/guide/history/commit-details/#compare) 때와 같이 다룹니다. 코드 리뷰 댓글이 있는 파일과 변경 블록에는 댓글 수가 표시되며 해당 댓글 스레드가 인라인으로 표시됩니다.

리퀘스트의 커밋이 저장소에 있는 상태에서는 도구 막대의 검색 필드에서 :ui[compare.commits]로 커밋을 검색하거나 :ui[history.changeset]로 변경 파일을 필터링할 수 있습니다. 검색어를 입력하면 해당하는 탭으로 자동으로 바뀝니다. 커밋을 이중 클릭해 전체 페이지 세부사항을 열면 본문을 포함한 전체 커밋 메시지가 표시되고, 도구 막대 검색은 :ui[history.changeset]만 남습니다.

대화에서 커밋을 이중 클릭하거나 <kbd>Return</kbd>을 누르면 커밋이 열립니다. 커밋을 오른쪽 클릭하면 해시를 복사할 수 있습니다. 본문의 링크를 클릭하면 링크가 열립니다.

:ui[pullRequests.commits]과 :ui[pullRequests.changeset]은 리퀘스트의 커밋이 내 저장소에 있어야 합니다. 아직 없으면 :ui[pullRequests.fetch]를 클릭합니다. Spooky가 내 브랜치를 바꾸지 않고 원격에서 커밋을 받아 옵니다.

GitLab은 머지 리퀘스트가 닫히거나 병합된 지 14일이 지나면 그 커밋을 더 이상 보관하지 않습니다. 그 뒤에는 :ui[pullRequests.fetch]로 받아 올 수 없고, Spooky가 커밋을 더 이상 가져올 수 없다고 알려 줍니다. 커밋이 아직 내 저장소에 없을 때만 해당합니다.

## CI/CD 상태 {#checks}

:ui[pullRequests.checks]에는 리퀘스트의 최신 커밋이 어떻게 되고 있는지 표시됩니다.

- **GitHub**: 그 커밋의 검사와 커밋 상태
- **GitLab**: 리퀘스트의 최신 파이프라인에 있는 작업

맨 위에 전체 상태가 있고, 그 아래에 검사나 작업마다 상태가 나열됩니다. 대기 중이거나 실행 중인 항목이 있는 동안에는 Spooky가 보기를 알아서 업데이트합니다.

목록에서 리퀘스트 행의 아이콘은 전체 상태를 나타냅니다. 포인터를 올려 두면 상태 이름이 표시됩니다. 검사도 파이프라인도 없는 리퀘스트에는 아이콘이 없습니다.

행 왼쪽의 삼각형을 클릭하면 아래에 단계나 로그가 표시됩니다. 다시 클릭하면 행이 접힙니다.

- **GitHub**: 대기 중이거나 실행 중인 GitHub Actions 작업은 단계와 경과 시간을 표시합니다. 펼쳐 둔 작업이 끝나면 전체 로그로 바뀌고, 작업이 건너뛰어지면 행이 접힙니다.
- **GitLab**: 파이프라인의 모든 작업을 펼칠 수 있습니다. 작업이 실행 중인 동안에는 로그도 상태와 함께 업데이트됩니다.

링크가 있는 검사나 작업은 행 오른쪽이나 컨텍스트 메뉴의 :ui[pullRequests.checks.openInBrowser]에서 열 수 있습니다. 단계 영역의 같은 버튼을 누르면 GitHub에서 실시간 로그를 볼 수 있습니다.

로그에는 타임스탬프와 색상 코드가 표시되지 않습니다. 텍스트는 선택해서 복사할 수 있습니다.

::screenshot[GitHub 풀 리퀘스트의 CI/CD 보기입니다. 실행 중인 unit tests 작업이 펼쳐져 각 단계의 상태와 경과 시간이 표시됩니다. 패널의 버튼으로 브라우저에서 실시간 로그를 열 수 있습니다.]{name="hosting-checks-running" frame="closeup"}

::screenshot[파이프라인이 실패한 머지 리퀘스트의 CI/CD 보기. install, typecheck, lint 작업은 통과했습니다. unit tests 작업은 실패했고, 그 행 아래에 로그가 표시됩니다. 로그 끝에는 실패한 테스트와 작업을 끝낸 오류가 있습니다. preview 작업은 건너뛰었습니다.]{name="hosting-checks" frame="closeup"}

## 리퀘스트 만들기 {#create}

소스 브랜치가 이미 원격에 있어야 합니다. 먼저 푸시한 다음 아래 중 하나를 합니다.

- 목록 맨 위의 추가 버튼을 클릭합니다.
- :ui[menu.repository > pr.create.menu](<kbd>⌃⌘P</kbd>)를 선택합니다.
- 사이드바에서 브랜치를 오른쪽 클릭하고 메뉴에서 :ui[pr.forBranch.create]{1="feature/units-toggle"}를 선택합니다. 브랜치에 이미 열린 리퀘스트가 있으면 항목이 :ui[pr.forBranch.show]{1="feature/units-toggle"}로 바뀝니다.

대화상자에서 다음과 같이 합니다.

1. :ui[pullRequests.source]와 :ui[pullRequests.target] 옆에서 원격과 그 원격의 브랜치를 선택합니다. 소스는 처음에 오른쪽 클릭한 브랜치나 현재 브랜치이고, 대상은 원격의 기본 브랜치입니다. 계정과 같은 인스턴스에 있는 원격만 나열됩니다. 소스가 다른 프로젝트에 있으면 포크에서 온 리퀘스트가 됩니다.
2. 제목은 처음에 소스 브랜치 이름입니다. 설명은 선택 사항입니다.
3. :ui[pr.create.submit]를 클릭합니다.

소스와 대상은 같은 브랜치일 수 없습니다.

소스와 대상 브랜치를 선택하면 Spooky가 병합 충돌 여부를 자동으로 확인하고, 충돌이 있는 파일을 알려 줍니다. 선택한 브랜치 사이에 이미 열린 리퀘스트가 있으면 대화상자가 이를 알리고 중복 생성을 막습니다.

## 토론하기 {#discuss}

댓글을 추가하려면 대화 끝의 :ui[pullRequests.addComment]를 클릭하거나 <kbd>⌘S</kbd>를 누릅니다.

대화 타임라인에는 댓글과 커밋 외에도 레이블, 마일스톤, 담당자, 제목, 대상 브랜치, 상태 등의 변경 기록과 특정 코드에 대한 리뷰 댓글 카드가 표시됩니다. 카드에는 코드 스니펫, 줄 번호, 오래됨/해결됨 상태가 함께 표시되며, 바로 답글을 달거나 편집 및 삭제할 수 있습니다.

설명과 댓글은 작업 목록, 접기 블록, 알림(alert), 구문 강조가 적용된 코드 블록, 표, 수식, 이모지, 각주, 이미지 등 GitHub 및 GitLab Markdown 문법을 폭넓게 지원합니다.

댓글에서 누군가를 언급하려면 `@`를 입력합니다. Spooky가 리퀘스트에 참여한 사람과 프로젝트의 멤버를 나열하고, 사용자 이름이나 이름을 이어서 입력하는 동안 목록을 좁힙니다. <kbd>↑</kbd>나 <kbd>↓</kbd>로 항목을 고르고, <kbd>Return</kbd>으로 사용자 이름을 넣고, <kbd>Esc</kbd>로 목록을 닫습니다.

::screenshot[@로 시작하는 새 댓글. 아래 목록에 sam, jonas, alex, mina, priya, leo가 이니셜, 전체 이름과 함께 나열됩니다. sam이 선택되어 있습니다.]{name="hosting-mention" frame="closeup"}

내가 쓴 댓글은 댓글에 있는 :ui[pullRequests.comment.edit]과 :ui[pullRequests.comment.delete]를 사용하거나 오른쪽 클릭합니다. 내 댓글을 이중 클릭해도 편집할 수 있게 열립니다. 댓글 삭제는 실행 취소할 수 없습니다.

GitLab에서는 :ui[pullRequests.comment.reply]로 어느 댓글에나 답글을 달 수도 있습니다. 답글은 GitLab의 같은 토론에 들어갑니다.

내가 만든 리퀘스트에서는 다음도 할 수 있습니다.

- 제목 바꾸기: 제목 옆의 :ui[pullRequests.edit]을 클릭하거나, 머리 부분을 오른쪽 클릭하고 메뉴에서 :ui[pullRequests.editTitle.menu]을 선택합니다.
- 설명 바꾸기: 설명 옆의 :ui[pullRequests.edit]을 클릭하거나, 설명을 오른쪽 클릭하고 메뉴에서 :ui[pullRequests.editDescription.menu]을 선택합니다.
- 제목, 설명, 대상 브랜치 바꾸기: 목록에서 리퀘스트를 이중 클릭하거나, 오른쪽 클릭하고 메뉴에서 :ui[pr.edit.menu]{1="#12"}을 선택합니다. 소스와 대상 프로젝트는 그대로입니다.

::screenshot[머지 리퀘스트의 제목을 편집하는 대화상자. 앱 아이콘, 제목, 설명이 표시됩니다. 제목 입력 필드에는 Add metric/imperial units toggle이 입력되어 있고, 오른쪽 아래에 취소와 변경 사항 저장 버튼이 있습니다.]{name="hosting-edit-title" frame="dialog"}

## 레이블 편집하기 {#labels}

리퀘스트의 레이블은 :ui[pullRequests.conversation]의 제목 아래에 있습니다.

- 레이블을 제거하려면 이름 뒤의 ×를 클릭합니다.
- 레이블을 추가하려면 :ui[pullRequests.labels.add]를 클릭하고 프로젝트의 레이블 중 하나를 선택합니다. 맨 위의 필드에 입력하면 목록이 걸러집니다.
- 레이블을 만들려면 :ui[pullRequests.labels.add]를 클릭한 다음 :ui[pullRequests.labels.new]을 클릭합니다. 이름을 입력하고 색상을 고른 뒤 :ui[pullRequests.createLabel.title]를 클릭합니다. Spooky가 프로젝트에 레이블을 만들고 리퀘스트에 추가합니다.

::screenshot[리퀘스트의 레이블 enhancement와 ui. 이름 뒤에 각각 ×가 있고, 그 뒤에 추가 버튼이 있습니다. 아래에는 프로젝트의 다른 레이블 목록이 열려 있고, 맨 위에 레이블 필터 필드, 맨 아래에 새 레이블… 항목이 있습니다.]{name="hosting-labels" frame="closeup"}

바꾼 내용은 바로 목록에 나타납니다. 계정에 레이블을 바꿀 권한이 없으면 서비스의 응답이 표시되고 레이블은 그대로입니다.

## 리퀘스트 체크아웃하기 {#checkout}

리퀘스트의 코드로 작업하려면 세부사항 맨 아래의 :ui[pullRequests.checkout]을 클릭하거나, 리퀘스트를 오른쪽 클릭하고 메뉴에서 :ui[pr.checkout.menu]{1="#12"}을 선택합니다.

로컬 브랜치의 이름을 입력하고 :ui[pullRequests.checkout]을 클릭합니다. 이름은 처음에 소스 브랜치 이름입니다. 포크에서 온 리퀘스트라면 `pullrequests/<author>/<branch>`입니다.

Spooky는 먼저 리퀘스트의 커밋을 받아 온 다음 브랜치를 체크아웃합니다.

- 그 이름의 로컬 브랜치가 이미 그 커밋을 가리키고 있으면 Spooky가 그 브랜치를 체크아웃합니다.
- 다른 곳을 가리키고 있으면 대화상자에 그렇게 표시됩니다. 다른 이름을 선택합니다.
- 둘 다 아니면 Spooky가 브랜치를 만듭니다. 같은 프로젝트에서 온 리퀘스트라면, 원격의 소스 브랜치가 같은 커밋에 있는 한 그 브랜치를 추적합니다.

추적 중인 파일에 변경 사항이 있으면 Spooky가 먼저 스태시할지 물어봅니다. [자동 스태시](/guide/work/stash/#auto-stash)를 참고하세요.

소스 브랜치를 추적하는 로컬 브랜치에 푸시하지 않은 커밋이 있으면 체크아웃할 수 없습니다. 그 브랜치가 현재 브랜치이고 이미 리퀘스트의 커밋에 있을 때도 체크아웃할 수 없습니다.

GitLab이 커밋을 더 이상 보관하지 않는 머지 리퀘스트는 커밋이 이미 내 저장소에 있을 때만 체크아웃할 수 있습니다.

## 리퀘스트 병합하기 {#merge}

세부사항 맨 아래의 :ui[pullRequests.merge]을 클릭합니다. 병합은 호스팅 서비스에서 이루어집니다. 실행 취소할 수 없습니다.

- **GitHub**: 저장소가 허용하는 것 중에서 :ui[pullRequests.mergeType]을 선택합니다. :ui[pullRequests.method.merge], :ui[pullRequests.method.rebase], :ui[pullRequests.method.squash]가 있습니다. Spooky는 지난번에 사용한 것을 골라 둡니다.
- **GitLab**: 대화상자에 프로젝트의 :ui[pullRequests.mergeStrategy]이 표시됩니다. 스쿼시하려면 :ui[pullRequests.squash]를 선택합니다. 프로젝트가 스쿼시를 허용하지 않으면 이 옵션이 없습니다. 프로젝트가 스쿼시를 요구하면 켜진 채로 고정됩니다.

:ui[pullRequests.deleteBranch]는 서비스에서 소스 브랜치를 제거합니다. 처음에는 프로젝트의 설정을 따릅니다.

리퀘스트를 병합할 수 없으면 대화상자에 이유가 표시됩니다. 예를 들어 초안이거나, 충돌이 있거나, 계정에 병합 권한이 없거나, 서비스가 아직 확인하는 중인 경우입니다.

병합한 뒤에는 Spooky가 원격에서 가져와서 원격의 브랜치를 최신 상태로 만듭니다.

## 리퀘스트 닫기 {#close}

세부사항 맨 아래의 :ui[pullRequests.close]를 클릭하고 확인합니다. 다시 열려면 호스팅 서비스로 갑니다.

:::note[서버 저장소]
목록, CI/CD 상태, 서비스에서 하는 모든 일은 Mac에서 나갑니다. 리퀘스트의 커밋 가져오기, 체크아웃, 병합 뒤의 가져오기는 서버에서 실행됩니다. :ui[pullRequests.commits]과 :ui[pullRequests.changeset]의 비교도 마찬가지입니다.
:::

서비스로 보내는 요청은 모두 :ui[activity.title] 윈도우의 :ui[activity.service] 페이지에 나타납니다. CI/CD 상태의 자동 업데이트는 나타나지 않습니다.

## 함께 보기

- [호스팅 계정](/guide/hosting/accounts/)
- [브랜치](/guide/branches/branches/)
- [브랜치 검토](/guide/branches/review/)
