# Rucoder

Rust(Tauri + GStreamer)製の画面録画・クリップ・配信アプリ。名前は Rust + recorder から。
Windows / macOS / Ubuntu で動かすことを目指している(いちばん機能がそろっているのは Windows)。

## 画面

録画: プレビューを見ながら撮る範囲を決め、右の欄で音源を選ぶ。

![録画の画面。プレビュー、録画するボタン、撮る音の一覧が並ぶ](docs/screen-record.png)

編集: 使う範囲と音源ごとの音量を決め、大きさの上限を選んで書き出す。

![編集の画面。映像のゲージと音源ごとの波形、書き出す大きさの選択が並ぶ](docs/screen-edit.png)

設定: 使わない機能をオフにすると、録画や編集の画面から消える。

![設定の画面。録画、圧縮、クリップなどの項目が並ぶ](docs/screen-settings.png)

画像は、見本のデータを入れた確認用の画面(`tools/ui_preview.mjs`)を撮ったもの。

## できること

録画
- 画面全体、ウィンドウ 1 つ、マウスでドラッグして決めた範囲を録画する。モニターが 2 台以上なら、どのモニターかを選ぶ
- 録画前のプレビューを見ながら、範囲とワイプ(カメラの小窓)の位置を決める
- 画質・解像度・1 秒のコマ数を選ぶ
- 保存する形式を選ぶ: MP4(標準)か MKV、圧縮は H.264(標準)か H.265
- 圧縮に使うものを選ぶ: 自動 / GPU(NVIDIA、Intel、AMD)/ Windows 標準 / CPU。録画、クリップ、書き出しのすべてに効く
- 音声だけを録る: MP3 / M4A / Opus / FLAC / WAV。音源ごとのファイルも一緒に保存する
- 保存先のドライブの空き容量と、いまの設定であと何時間録れるかを表示する
- 音源を好きな数だけ足し、右クリックでアプリやマイクを割り当てる。音源ごとに別の音声トラックで保存する
- 直前の 15 秒〜2 分をクリップとして保存する(リプレイ)
- RTMP で配信する(YouTube Live、Twitch など)
- 録画の開始、停止、クリップ保存をショートカットキーで行う
- 通知領域に常駐し、PC の起動時に自動で開く
- 録画の開始や保存を、画面の隅に数秒だけ通知する(録画には映らない)。位置・時間・モニターを選べる

編集
- 使う範囲を、映像のゲージの上でドラッグして決める
- 音源ごとに音量と消音を調整する(波形つき)
- ファイルの大きさの上限(10 / 20 / 50 MB など)を決めて書き出す
- 書き出した動画を Discord に送る

設定
- 使わない機能をオフにして、画面から消す

## OS ごとの対応状況

| | Windows | Ubuntu | macOS |
|---|---|---|---|
| 画面全体の録画 | 確認済み | X11 は確認済み、Wayland は未確認 | 未確認 |
| ウィンドウ・範囲の録画 | 確認済み | 未対応 | 未対応 |
| プレビュー | 確認済み | X11 のみ、未確認 | 未確認 |
| PC の音 | 確認済み | 確認済み | 未対応 |
| アプリごとの音 | 確認済み | 未対応 | 未対応 |
| マイクの機器を選ぶ | 確認済み | 未対応(既定のマイクのみ) | 未対応(既定のマイクのみ) |
| カメラ | 実機未確認 | 実機未確認 | 未確認 |
| クリップ、RTMP 配信 | 確認済み | 確認済み | 未確認 |
| 編集(範囲、音の調整、容量指定) | 確認済み | 処理のみ確認済み | 未確認 |

「未確認」はコードは書いてあるが、その OS の実機で動かしていないという意味。
Ubuntu の「確認済み」は、Windows 上の WSL(Ubuntu 26.04)で自動テストを通したもので、
Ubuntu を直接入れた PC ではまだ動かしていない。
Discord への送信は、手元の小さなサーバーに向けた送信で確認したもので、実際の Discord にはまだ送っていない。
ウィンドウ単位の録画は、隠れた状態のウィンドウ(裏で待機している設定アプリなど)は一覧に出さない。
Windows 10 では、録画中のウィンドウに黄色い枠が出ることがある(OS の仕様)。

形式について
- VVC(H.266)と AV1 は選べない。GStreamer に VVC の部品がなく、AV1 は RTX 30 シリーズに専用回路がなく、CPU では重すぎるため
- 配信(RTMP)は H.264 だけ。H.265 を選んでいても、配信するときは H.264 になる
- H.265 の動画をアプリの中で再生できない PC では、GPU でプレビュー用の軽い H.264 の映像とサムネイルを作って表示する(書き出しは元の動画から)
- 音声だけの録音では、リプレイ(クリップ)、ワイプ、配信は使えない

「PC の音すべて」と、個別に録るアプリ
- 個別に録るアプリ(Discord、Spotify など)の音は、「PC の音すべて」から除く
- 除くアプリが 1 つなら Windows の「除いて録る」機能を、2 つ以上なら「音量ミキサーに並ぶほかのアプリを 1 つずつ録って混ぜる」方法を使う。録画中にあとから鳴り始めたアプリも 2 秒ほどで加わる
- Windows のシステムの効果音(通知音など)は、2 つ以上を除くときは「PC の音すべて」に入らない

音声トラックの決まりごと: 音源が 2 つ以上あると、1 本目に全部を混ぜた音、2 本目以降に音源ごとの音が入る。
編集で書き出すと、音源を調整後の音量で混ぜ直した 1 本になる。

## セットアップ

どの OS でも Rust(1.96 以上)と Node.js が必要。そのうえで OS ごとに GStreamer などを入れる。
Rust は apt などの版だと古いことがあるので、[rustup](https://rustup.rs/) で入れる。

### Windows

1. Rust、Node.js、Visual Studio の「C++ によるデスクトップ開発」を入れる。
2. GStreamer を入れる。

   ```powershell
   winget install gstreamerproject.gstreamer
   ```

3. 起動する。`dev.ps1` が GStreamer の場所を設定してから `npm run dev` を実行する。

   ```powershell
   npm install
   powershell -ExecutionPolicy Bypass -File .\dev.ps1
   ```

### Ubuntu

1. 必要なパッケージを入れる(Tauri 用と GStreamer 用)。

   ```bash
   sudo apt install build-essential curl file pkg-config libssl-dev \
     libwebkit2gtk-4.1-dev libxdo-dev libayatana-appindicator3-dev librsvg2-dev \
     libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
     gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad \
     gstreamer1.0-plugins-ugly gstreamer1.0-libav gstreamer1.0-pipewire \
     gstreamer1.0-pulseaudio gstreamer1.0-x
   ```

2. 起動する。

   ```bash
   npm install
   npm run dev
   ```

Wayland(今の Ubuntu の標準)では、開始のたびに「どの画面を共有するか」を選ぶダイアログが出る。

### macOS

1. Xcode Command Line Tools と GStreamer を入れる。

   ```bash
   xcode-select --install
   brew install gstreamer pkg-config
   ```

2. 起動する。

   ```bash
   npm install
   npm run dev
   ```

初回は「画面収録」「カメラ」「マイク」の許可を求められる。`npm run dev` で動かしている間は、
許可の対象はターミナルアプリになる(システム設定 > プライバシーとセキュリティ)。

## 常駐させて使う(Windows)

開発用の起動(`dev.ps1`)ではなく、配布用にビルドした実行ファイルを使う。

```powershell
powershell -ExecutionPolicy Bypass -File .\dev.ps1 build
```

できた `src-tauri\target\release\rucoder.exe` を起動し、設定画面で
「PC の起動時に自動で開く」をオンにする。
自動起動に登録されるのは、オンにしたときに動いていた実行ファイル。

この実行ファイル単体は GStreamer を PATH から探すので、ユーザー環境変数 PATH に
GStreamer の `bin` フォルダが入っている必要がある。
人に配るときは、次のインストーラーを使う(GStreamer を入れていない PC でも動く)。

## インストーラーを作る(Windows)

GStreamer の必要なファイルだけをアプリに同梱したインストーラーを作る。
Visual Studio の C++ ツール(`dumpbin.exe`)が必要。

```powershell
powershell -ExecutionPolicy Bypass -File .\dev.ps1 installer
```

このコマンドは次の 3 つを順に行う。

1. アプリ本体をビルドする。
2. `tools\bundle_gstreamer.ps1` で、アプリが使うプラグインとそれが必要とする DLL を
   `src-tauri\gstreamer-dist` に集める(約 53 MB。GPL の x264 が混ざると止まる)。
3. `src-tauri\tauri.bundle.conf.json` の設定でインストーラーを作る。できる場所は
   `src-tauri\target\release\bundle\nsis\Rucoder_0.1.0_x64-setup.exe`(約 17 MB)。

インストール先では、`rucoder.exe` の隣に GStreamer の DLL、`gstreamer\plugins` に
プラグインが置かれる。アプリは起動時にこのフォルダがあればそちらを使い、
なければ PC に入っている GStreamer を使う(`main.rs` の `use_bundled_gstreamer`)。

同梱しているソフトのライセンスは `THIRD-PARTY-NOTICES.txt` にまとめてあり、
インストーラーにも入る。映像の圧縮は GPU(NVIDIA)→ Windows 標準 → OpenH264 の順に
使えるものを選ぶ。GPL の x264 は同梱しない。

## テスト

実際に画面を数秒録画するテスト。`src-tauri` フォルダで実行する
(Windows では `dev.ps1` と同じ環境変数を設定してから)。

```bash
cargo test -- --include-ignored --test-threads=1
```

配信のテストは、先に簡易 RTMP サーバーを起動し、環境変数 `TEST_RTMP_URL` を設定すると動く。

```bash
python tools/rtmp_test_server.py
TEST_RTMP_URL=rtmp://127.0.0.1/live/test cargo test streams -- --ignored --test-threads=1
```

## コードの場所

| ファイル | 役割 |
|---|---|
| `src/index.html`、`src/style.css` | 画面の骨組みと見た目 |
| `src/state.js` | 保存する設定、タブ、メニューなどの共通部分 |
| `src/record.js` | 録画画面(プレビュー、範囲とワイプのドラッグ、音源、録画とクリップ、一覧) |
| `src/edit.js` | 編集画面(範囲、音ごとの調整と波形、容量指定、書き出しと送信) |
| `src/settings.js` | 設定画面(機能のオン・オフ、ショートカットキー)と、起動時の処理 |
| `src-tauri/src/main.rs` | 画面から呼ばれる関数と、アプリ全体の状態 |
| `src-tauri/src/recorder.rs` | 録画・合成・配信の本体(GStreamer のパイプライン) |
| `src-tauri/src/replay.rs` | 直前の映像をメモリに持ち、クリップとして保存する処理 |
| `src-tauri/src/preview.rs` | 録画前のプレビュー |
| `src-tauri/src/editor.rs` | 編集(切り出し、音の混ぜ直し、容量指定、波形) |
| `src-tauri/src/share.rs` | Discord への送信 |
| `src-tauri/src/platform.rs` | OS ごとに違う、画面と音声の取り込み方 |
| `src-tauri/src/portal.rs` | Ubuntu(Wayland)で画面共有の許可をもらう処理 |
| `tools/rtmp_test_server.py` | 配信テスト用の簡易 RTMP サーバー |
| `tools/ui_test.mjs` | 画面を自動操作して全体を確かめるテスト(Windows) |
| `tools/ui_preview.mjs` | 画面だけをブラウザで開いて見た目を確かめる(録画などはにせの返事。`node tools/ui_preview.mjs`) |

## ライセンス

MIT License(`LICENSE`)。同梱するソフトのライセンスは `THIRD-PARTY-NOTICES.txt` にある。
