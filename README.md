# Jarvis（旧称 terp）

ターミナルを複数開いて素早く切り替え、残タスクを1枚の画面で決めるための macOS 用アプリ。アプリの表示名は Jarvis で、リポジトリ・実行ファイル・設定の置き場所の名前は terp のままである。左の一覧で開いているターミナルを確かめ、キー1つで切り替える。`claude`・`codex` などの CLI が、通常のターミナルと同じように動く。

![アイコン](build/icon.png)

## できること

- リポジトリとターミナルを「仕事」「個人」などのワークスペースに分け、シェルを生かしたまま切り替える（`⌃⌘1`〜`⌃⌘9`・`⌃⌘[`・`⌃⌘]`）。
- リポジトリとターミナルをお気に入りにして強調色で示し、ワークスペースごとの最後のタブと分割配置を戻す。
- `⌘M` の「全体の一覧」で全ワークスペースの端末を縮小画面で見渡し、検索・矢印キー・クリックで切り替える。
- AI エージェントの考え中・許可待ち・終わったを一覧とタブに表示し、作業行の印・Dock の件数・`⌘⇧J` から要対応の端末を見つける。
- AI エージェントの応答の終わりやベルを macOS の通知で知らせ、押すと元の端末へ移る。通知条件と音は設定で変える。
- git の履歴を枝の線付きで閲覧し、検索・ファイルでの絞り込み・コミットの詳細と差分の表示ができる（`⌘⇧H`）。
- 左の一覧に、開いているターミナルの名前・動いているプログラム・作業場所・状態を出す。
- 左の一覧で Claude のサブエージェントと `codex exec` の動きを確かめ、Claude の記録をタブで読む。
- `claude` が端末のタイトルに出す会話の題名を、一覧の名前にする。応答が終わると、見ていないターミナルに通知の印を付ける。
- タブや一覧の項目をドラッグして画面を最大6枠に分け、境目で大きさを変える。`⌘\` で右に分割し、`⌘⌥` と矢印キーで隣の枠へ移る。
- Finder のファイルやフォルダを落として、ターミナルやエディタにパスを入力する。右のファイル一覧からは `⌥` を押しながら落とす。
- `⌘T` と一覧の下のボタンで、表示中と同じ作業場所に新しいターミナルを開く。
- `⌘1`〜`⌘9`・`⌃Tab`・`⌘⇧[`・`⌘⇧]` で切り替える。`⌘W` で閉じる。
- 右の「ファイル」から文字のファイルをタブで編集し、`⌘S` で保存する。外での変更を自動で取り込み、未保存の変更があれば確認する。
- ターミナルに出たファイルのパスをクリックしてタブで開き、指定された行・桁へ移る。フォルダは Finder で表示する。
- テーマ・強調色・フォント・背景の透過とぼかしを設定ファイルで変える。Ghostty のテーマをそのまま読む。
- 設定画面の「Ghostty から取り込む」で、テーマ・フォント・透過・余白・コントラスト・カーソルを差分の確認後に取り込む。
- `⌘⇧K` の「タスクの画面」を別の窓で開き、Slack・GitHub・Backlog と手動のタスクから拾った残タスクを、承認・却下・完了・待ちのボタンで決める。
- 設定でテーマを絞り込み、プレビューで比べて選ぶ。3つの質問から、手元の claude で好みのテーマを作る。

## 動かす

macOS（Apple Silicon）・Rust・Xcode が要る。本体は `terp-rs/` にある。

```sh
terp-rs/scripts/bundle.sh
```

`terp-rs/target/release/bundle/Jarvis.app` ができる。`/Applications/Jarvis.app` が同じバンドル ID（`local.terp.gpui`）なら、作った版をそこへ写す。旧名の `/Applications/terp.app` が同じバンドル ID なら、名前を `Jarvis.app` に変えてから写す。写さないときは `TERP_INSTALL=0` を付ける。初めて入れるときは、できた `Jarvis.app` を `/Applications` へ写す。

手元の証明書「terp local signing」があればそれで署名し、無ければ ad-hoc 署名にする。ad-hoc 署名は作り直すたびに別のアプリとみなされ、macOS の許可を毎回求められる。

## 設定

`⌘,` で設定の画面を開いて変える。変えたらすぐ反映される。設定は `~/.config/terp/config.json` に書かれ、手で書き換えても保存した瞬間に反映される（メニューの「設定ファイルを開く」で開ける）。`agents` は「AI エージェント」の登録一覧でも編集できる。登録一覧は件数付きの「連携中」「未連携」に分かれ、未連携は初め畳まれている。

```json
{
  "theme": "Catppuccin Mocha",
  "accent": null,
  "fontFamily": "\"JetBrains Mono\", Menlo, monospace",
  "fontSize": 14,
  "backgroundOpacity": 0.85,
  "backgroundBlur": 20
}
```

| 項目 | 内容 |
| --- | --- |
| `theme` | Ghostty のテーマの名前。`~/.config/terp/themes`・`~/.config/ghostty/themes`・Ghostty.app 付属のテーマの順に探す |
| `accent` | 強調色。`null` ならテーマのカーソルの色 |
| `backgroundOpacity` | 背景の不透明度（0.2〜1） |
| `backgroundBlur` | 窓の後ろのぼかし。`true`（半径 20）か半径の数値 |
| `agents` | 起動のボタンに足す AI エージェント。`[{ "command": "名前か絶対パス", "label": "表示名", "args": "引数", "bypassArgs": "確認を飛ばす引数" }]`。claude・codex などよく使われるものは書かなくても探す |
| `skipApprovals` | `true` なら、エージェントをファイルの読み書きやコマンドの実行の確認なしで起動する（claude は `--dangerously-skip-permissions` など）。⌥ を押しながらボタンを押すと逆になる。既定は `false` |
| `mainAgent` | タブの並びの隣のボタンで、プルダウンなしで起動するエージェントの `command`。書かなければ、見つかった最初のもの |

ぼかしは macOS の非公開の関数（`CGSSetWindowBackgroundBlurRadius`）を呼んでいる。macOS の更新で使えなくなった場合は、ぼかしだけが無くなり、透過は残る。

## タスクの画面

`⌘⇧K` かメニューの「表示」→「タスクの画面」で開く。端末の窓とは別の窓で、別の画面に出したままにできる。閉じても取得は裏で続く。

- 項目は work-inbox の常駐（Slack・GitHub・Backlog の自分宛ての項目を手元に集める道具）から60秒ごとに読む。担当の課題・レビューの依頼は規則で候補にし、会話は手元の `claude` が、依頼かどうかと片付いているかを判定する。
- 候補は「承認を待つもの」に出る。承認すると「今動かすもの」へ移り、完了・待ちを行のボタンで決める。
- 記録は `~/.local/state/jarvis/tasks.json`、手動のタスクは `~/.local/state/tasks/manual.md`、用語集は `~/.local/state/jarvis/glossary.md` に置く。
- 以前の常駐（Python の Jarvis）が動いている間と、別の Jarvis が先に起動している間は、表示のみになる。

work-inbox の常駐を Jarvis から起動するには、設定の `workInboxCommand` に起動のコマンドを書く。

```json
{
  "workInboxCommand": ["/usr/bin/python3", "-I", "/path/to/work-inbox/core/server/cli.py", "serve"]
}
```

- 常駐が止まっていれば、取得のたびに起動し直す。起動し直す間隔は30秒以上あける。
- launchd などが先に常駐を動かしていれば、それを使い、重ねて起動しない。
- Jarvis を終了すると、Jarvis が起動した常駐も止まる。Jarvis が異常終了したときは常駐が残り、次に起動した Jarvis がそれを使う。
- 常駐の出力は work-inbox の状態の置き場所の `server.log` に足す。

## 設計

方針・採らなかった案・既知の落とし穴は [docs/design.md](docs/design.md) にまとめている。

## ライセンス

[MIT](LICENSE)

エージェントのアイコンは [Lobe Icons](https://github.com/lobehub/lobe-icons)（MIT）を使用している。
各ロゴは各社の商標であり、terp は各社と関係がない。詳細は [NOTICE.md](terp-rs/assets/agents/NOTICE.md) を参照。
