---
title: "Git과 SVN"
description: "Mac에 SVN 저장소를 복제하고, 리비전을 가져오고, 브랜치를 업데이트하고, Git 커밋을 SVN에 게시합니다."
---

Spooky는 `git svn`으로 Mac의 Git 저장소와 SVN 저장소를 동기화합니다. SVN에서 복제하거나 [저장소 창](/guide/repositories/manager/)에서 기존 `git svn` 작업 복사본을 열 수 있습니다.

## 시작하기 전에 {#requirements}

:ui[app.name > settings.title > settings.gitConfig]에서 선택한 Git으로 `git svn --version`을 실행합니다. 실패하면 `git-svn`과 Subversion용 Perl 바인딩을 설치하거나 둘 다 포함된 Git을 선택합니다. 서버에서 로그인이나 인증서 신뢰 설정이 필요하면 먼저 Mac의 SVN 클라이언트에서 설정합니다.

## SVN 저장소 복제하기 {#clone}

저장소 창의 추가 메뉴에서 :ui[svn.clone]을 선택합니다. SVN URL과 이 Mac의 빈 대상 폴더를 입력합니다. 아직 만들지 않은 폴더도 지정할 수 있습니다.

::screenshot[SVN 복제 대화상자에 저장소 URL과 이 Mac의 대상 폴더가 입력되어 있고, 표준 레이아웃이 선택되어 있습니다.]{name="svn-clone" frame="dialog"}

:ui[svn.layout]을 선택하고 :ui[clone.submit]을 클릭합니다. 진행 상황은 저장소 목록에 표시됩니다. :ui[toolbar.clone]에서 취소하거나 재시도할 수 있습니다.

- :ui[svn.layout.single] — 프로젝트의 `trunk`처럼 추적하려는 SVN 경로의 전체 URL을 입력합니다.
- :ui[svn.layout.standard] — `trunk`, `branches`, `tags`가 들어 있는 프로젝트의 URL을 입력합니다.
- :ui[svn.layout.custom] — 프로젝트 URL과 :ui[svn.trunk]를 입력합니다. 프로젝트에서 사용한다면 :ui[svn.branches]와 :ui[svn.tags]도 입력합니다.

## 리비전 가져오기와 업데이트 {#sync}

저장소의 사이드바에서 :ui[svn.remotes] 아래 해당 원격의 메뉴를 엽니다. 원격을 펼치면 추적 참조를 볼 수 있습니다. 일반 Git 원격은 :ui[svn.gitRemotes] 아래에 따로 표시됩니다.

- :ui[svn.fetch] — 리비전을 다운로드하고 SVN 추적 참조를 업데이트합니다. 현재 브랜치의 위치는 그대로입니다.
- :ui[svn.update] — 리비전을 가져와 현재 브랜치를 SVN의 최신 리비전 위로 리베이스합니다. 먼저 로컬 변경 사항을 커밋하거나 스태시하세요. 충돌이 발생하면 [충돌 보기](/guide/work/conflicts/)에서 계속하거나 중단할 수 있습니다.

## 커밋 게시하기 {#publish}

작업 복사본이 깨끗하고 비어 있지 않은 커밋이 선형으로 이어져 있으면 :ui[svn.publish]를 선택합니다. 확인하기 전에 대상 URL과 커밋 수를 확인하세요. 게시하면 로컬 Git 커밋의 해시가 바뀔 수 있습니다.

::screenshot[SVN 게시 확인 대화상자에 트렁크 URL이 표시되고 커밋 두 개를 게시할지 묻습니다.]{name="svn-publish" frame="dialog"}

게시가 중단되고 메뉴에 :ui[svn.verify]가 표시되면 다시 게시하기 전에 실행합니다. :ui[activity.title]에서 확인된 SVN 리비전과 남은 커밋 수를 볼 수 있습니다. 이미 게시한 변경 사항이 로컬 브랜치에 남아 있으면 SVN에서 브랜치를 업데이트한 다음 다시 확인합니다.
