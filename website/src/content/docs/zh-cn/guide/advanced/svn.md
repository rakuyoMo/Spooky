---
title: "Git 与 SVN"
description: "在 Mac 上克隆 SVN 仓库、获取修订、更新分支，并将 Git 提交发布到 SVN。"
---

Spooky 用 `git svn` 在这台 Mac 上用 Git 仓库跟踪 SVN 仓库。你可以从 SVN 克隆，也可以用 [仓库管理窗口](/guide/repositories/manager/) 打开已有的 `git svn` 工作副本。

## 开始之前 {#requirements}

用 :ui[app.name > settings.title > settings.gitConfig] 里选中的 Git 程序运行 `git svn --version`。如果运行失败，安装 `git-svn` 和 Subversion 的 Perl 绑定，或选择已经装好它们的 Git。服务器需要登录或信任证书时，先在这台 Mac 的 SVN 客户端里完成设置。

## 克隆 SVN 仓库 {#clone}

在仓库管理窗口的添加菜单里选 :ui[svn.clone]。填写 SVN 地址与这台 Mac 上的空目标文件夹，目标也可以是尚未创建的文件夹。

::screenshot[SVN 克隆对话框，已填写仓库地址和这台 Mac 上的目标文件夹，并选中标准布局。]{name="svn-clone" frame="dialog"}

选择 :ui[svn.layout] 后点 :ui[clone.submit]。进度显示在仓库列表里，也可以通过 :ui[toolbar.clone] 取消或重试。

- :ui[svn.layout.single] — 填你想跟踪的 SVN 路径的完整地址，例如项目的 `trunk`。
- :ui[svn.layout.standard] — 填包含 `trunk`、`branches` 和 `tags` 的项目地址。
- :ui[svn.layout.custom] — 填项目地址与 :ui[svn.trunk]，再按项目的布局填写 :ui[svn.branches] 和 :ui[svn.tags]。

## 获取与更新 {#sync}

在仓库侧边栏的 :ui[svn.remotes] 下，打开对应远端的菜单。展开远端可以浏览它的跟踪引用。普通的 Git 远端单独列在 :ui[svn.gitRemotes] 下。

- :ui[svn.fetch] — 下载修订并更新 SVN 跟踪引用，当前分支保持原位。
- :ui[svn.update] — 获取修订，再把当前分支变基到 SVN 的最新修订上。先提交或储藏本机改动。变基因冲突停下时，在 [冲突视图](/guide/work/conflicts/) 继续或中止。

## 发布提交 {#publish}

工作区干净、待发布的是一串线性的非空提交时，选择 :ui[svn.publish]。确认前先核对目标地址和提交数量。发布可能改变本机 Git 提交的哈希。

::screenshot[SVN 发布确认框，显示主线地址，并询问是否发布两笔提交。]{name="svn-publish" frame="dialog"}

如果发布中断后菜单出现 :ui[svn.verify]，再次发布前先用它核实。在 :ui[activity.title] 里查看已确认的 SVN 修订和剩余提交数。如果本机分支还包含已经发布的改动，先从 SVN 更新分支，再核实一次。
