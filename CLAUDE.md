# Jarvis（terp）の改修の手引き

AI エージェントがこのリポジトリを直すときに、最初に読む資料である。使い方は `README.md`、Rust 版の本体は `terp-rs/` にある。

`docs/design.md` は Electron 版の設計を書いたものであり、Rust 版の作りとは一致しない。食い違うときは `terp-rs/src` のコードを正とする。

## 試験とビルド

```sh
cd terp-rs
cargo test                                # 単体の試験
TERP_INSTALL=0 scripts/bundle.sh          # アプリを作るだけで、/Applications へ写さない
scripts/bundle.sh                         # 作って /Applications/Jarvis.app へ写す
```

- `cargo` が PATH に無いときは `~/.cargo/bin/cargo` を使う。
- 直したら `cargo test` を通してから終える。警告も残さない。
- `scripts/bundle.sh` は、動いている Jarvis を止めずに写す。動いている Jarvis は、利用者が席を外している間に自分で新しい版へ開き直す（`src/relaunch.rs`）。

## してはいけないこと

- 動いている Jarvis と同時に、作ったアプリをもう1つ起動しない。状態ファイル（`~/.local/state/jarvis/tasks.json`）の書き手は1つであり、2つ目は書き手を奪い合う。
- 利用者の使っている Jarvis を終了・再起動しない。新しい版への入れ替えは、Jarvis が利用者の不在を見て自分で行う。
- 試験で利用者の設定（`~/.config/terp/`）と状態（`~/.local/state/jarvis/`）を書き換えない。試験は一時フォルダを使う。
- push しない。
- push の前の点検は `.githooks/pre-push` が行う（`git config core.hooksPath .githooks` で有効にする）。送るコミットの差分の追加行と説明文を、gitleaks と手元の語の一覧（`git config guard.denyWords`、既定は `~/.config/git-guard/deny-words.txt`）で照らす。語の一覧はリポジトリに入れない。

## ファイルの役割

`TerpApp`（`app.rs`）が窓の中身の状態を持つ。機能ごとの処理は、同じ `TerpApp` に対する `impl` を別のファイルに分けて書く。新しい機能を足すときも、`app.rs` に処理を足さず、機能のファイルを作るか、近い機能のファイルに足す。

| まとまり | ファイル |
| --- | --- |
| 窓の状態と組み立て | `app.rs`・`main.rs`（モジュールの宣言・ショートカット） |
| 端末の開閉と並び | `sessions.rs`・`panes.rs`・`state.rs`・`snapshot.rs` |
| タブの名前 | `tab_names.rs` |
| 選択の移動 | `navigation.rs` |
| ドラッグ | `drag.rs` |
| 窓の飾りの描画 | `chrome.rs`・`ui.rs`・`tooltip.rs`・`pets.rs`・`wallpaper.rs` |
| 重ねて出すもの | `overlay.rs`（メニュー・確認の窓）・`overview.rs`（全体の一覧） |
| 端末そのもの | `terminal.rs`・`terminal_view.rs`・`keys.rs`・`search.rs`・`links.rs` |
| シェルを持つ常駐のプロセス | `ptyhost.rs`・`host_link.rs` |
| エージェント | `agent.rs`・`agents.rs`・`agent_launch.rs`・`attention.rs`・`permission.rs`・`inputbox.rs`・`transcript.rs` |
| 左の一覧と右の面 | `sidebar.rs`・`projects.rs`・`offers.rs`・`rightpanel.rs`・`git.rs`・`gitops.rs` |
| ファイルの閲覧と編集 | `editor.rs`・`filetabs.rs`・`textbuf.rs`・`rows.rs`・`syntax.rs`・`markdown.rs` |
| 新しい版への入れ替え | `relaunch.rs`（席を外している間の開き直しと、状態の引き継ぎ） |
| 設定と見た目 | `config.rs`・`settings.rs`・`agentsettings.rs`・`appearance.rs`・`ghostty.rs`・`themeai.rs`・`themegen.rs`・`dock.rs` |
| 小さいターミナル | `quick.rs` |
| AI の手伝い | `assist.rs`・`prompts.rs`（指示文の差し替え） |
| タスクの画面 | `taskboard.rs`（画面）・`tasks/`（取得・判定・保存。画面を知らない） |
| 引き継ぎ資料 | `handoff/`（資料の形と `terp handoff` の命令。画面を知らない）・`tasks/handoff_link.rs`（タスクとのつなぎ） |
| 入力欄 | `input.rs` |
| 会話の画面（claude・codex の会話を読み物と入力欄で出す） | `conversation.rs`（画面・記録の読み物・出し分け）・`slash.rs`（コマンドの候補）・`usage.rs`（文脈と利用の枠の使用量） |

各ファイルの1行目に、そのファイルの役割を書く。

## Jarvis が自身を直すとき

`⇧⌘I`（メニューの「Jarvis に改修を頼む…」）の依頼は、`src/selfedit.rs` が次の順で処理する。

1. 統合用のブランチ `jarvis/live` から `jarvis/req-<番号>` を切り、`~/claude-work/jarvis-self/<番号>` に worktree を作る。
2. その中で claude にこの手引きを読ませて直させる。claude に許すのは、読み書きと `cargo` の check・test・build だけである。
3. Jarvis が自分で `cargo test` を回し、通ればコミットして `jarvis/live` を進め、`scripts/bundle.sh` で `/Applications` へ写す。

手で直すときも `jarvis/live` を起点に別のブランチを切り、終えたら `git branch -f jarvis/live <ブランチ>` で早送りする。`jarvis/live` そのものは checkout しない（checkout していると、Jarvis が `jarvis/live` を進められない）。`jarvis/live` を置いていくと、次の依頼が古い版から始まる。

## 再起動なしで変えられるようにする

利用者が後から調整しそうな値は、コードに直書きせず、設定から読む。

- 画面の寸法: `crate::ui::size("名前", 既定値, cx)` で読む。利用者は `config.json` の `ui` に名前と値を書く。名前を足したら、`README.md` の `ui` の表に1行足す。
- AI への指示文: `crate::prompts::system("名前", 組み込みの文)` で読む。組み込みの文は `pub const` で置き、`prompts.rs` の `builtins()` に足す。名前を足したら、`README.md` の指示文の表に1行足す。
- 設定ファイルは保存すると自動で読み直される。指示文のファイルは呼ぶたびに読む。

## 書き方

- コメント・画面の文言・コミットメッセージは日本語で書く。コメントには、採らなかった案とその理由を書く。
- ボタンは、写す・閉じる・削除・検索・設定のように広く通じる印があればアイコンだけにし（`crate::ui::icon_button`、説明はツールチップ）、通じる印の無い操作だけ文字を添える。印が `assets/icons/` に無ければ、同じ線の太さ（1.8）の SVG を足す。
- 画面の部品は gpui で書く。押した所の近くに出すものは `gpui::anchored`、画面の上に重ねるものは `gpui::deferred` を使う（例: `overlay.rs`・`taskboard.rs` の用語のポップアップ）。
- `tasks/` の処理は画面に依存させず、単体の試験を付ける。
- 試験のデータは中立な値（`test_user_01`・`example.com`）にし、実在の人・会社・案件の名前を書かない。
