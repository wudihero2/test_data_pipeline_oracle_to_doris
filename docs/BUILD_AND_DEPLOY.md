# rust-fast 編譯與部署到 Airflow pod

用 BashOperator 執行 Rust binary，binary 透過 S3 sync 跟 DAG 一起送到 pod。本文整理編譯、效能和部署三方面的注意事項。

> 文中數字都來自本機 colima（arm64，8 vCPU）的實測：100 萬筆、30 欄、8 個 worker。正式環境請用同樣方法重測。

---

## 1. 先確認 pod 的平台

Mac 上直接 `cargo build` 產生的是 macOS arm64 執行檔，Linux pod 執行不了。先查 pod 的平台：

```bash
kubectl exec <airflow-worker-pod> -- sh -c 'uname -m; ldd --version | head -1'
# x86_64 / aarch64        → 決定編譯平台 linux/amd64 或 linux/arm64
# ldd (Debian GLIBC 2.36) → 必須 ≥ 2.34（見 3.4）
```

| pod 的 `uname -m` | Docker `--platform` | 說明 |
|---|---|---|
| `x86_64` | `linux/amd64` | 一般 Intel / AMD node |
| `aarch64` | `linux/arm64` | AWS Graviton 等 ARM node |

---

## 2. 編譯

用 `bench/rust/build-linux.sh`，在 Mac（Apple Silicon）或 x86 的 CI 上都能用：

```bash
bench/rust/build-linux.sh amd64   # x86_64 node
bench/rust/build-linux.sh arm64   # ARM node（Graviton）
```

產出與檢查結果（本機實測）：

```
--- target-linux-amd64/x86_64-unknown-linux-gnu/release/bench
  Machine:                           Advanced Micro Devices X86-64
 (NEEDED)  Shared library: [libgcc_s.so.1]
 (NEEDED)  Shared library: [libc.so.6]
requires glibc >= GLIBC_2.34
```

script 做的事：
- 在 Docker 的 `rust:1-bookworm` 裡編譯。Debian bookworm 是 glibc 2.36，跟 Airflow 官方 image 同一個基底。
- **目標架構跟主機不同時，用 gcc 的交叉編譯工具鏈，不用 QEMU 模擬。** 實測在 Apple Silicon 上用 `--platform linux/amd64` 模擬編譯，gcc 在編 `aws-lc-sys` 時會直接 segfault（`internal compiler error: Segmentation fault`），而且跑了 5 分 40 秒才失敗。交叉編譯是原生速度，第一次約 1 分鐘。
- 編完印出架構、動態依賴和最低 glibc 版本，上傳前看一眼，確認不是 Mac 版、架構也沒錯。
- 輸出放在 `target-linux-<arch>/`，跟 Mac 本機的 `target/` 分開，避免 cargo 拿錯快取。`.gitignore` 已排除 `target*/`。

已驗證：交叉編譯出來的 x86_64 binary 在 amd64 的 `debian:bookworm-slim` 容器裡實際跑過 8 個 worker 寫入 Doris，checksum 跟 Mac 上跑的完全一樣。

---

## 3. 跟效能有關的編譯注意事項

### 3.1 一定要 release build

`cargo build` 不加 `--release` 是 debug build，沒有最佳化。這種程式通常會慢好幾倍，和前面的測試數字完全無法比較。

`Cargo.toml` 已設定：

```toml
[profile.release]
opt-level = 3       # 最高最佳化
lto = true          # 跨 crate 的連結期最佳化：oracledb、arrow 的函式可以被 inline 進主程式
codegen-units = 1   # 整個 crate 一起最佳化，編譯較慢、執行較快
```

**原理：** 熱點迴圈每一列都會呼叫 driver 的解碼函式和 `Row::get`，100 萬筆 × 30 欄 = 3,000 萬次。LTO 讓這些跨 crate 的小函式能被 inline，省下函式呼叫的成本，也讓編譯器能把整個迴圈一起最佳化。

**可選：** 加 `strip = true` 去掉除錯符號，binary 會變小、S3 sync 比較快，**不影響執行速度**。缺點是 crash 時 backtrace 看不到函式名稱。

### 3.2 不要用 `-C target-cpu=native`

`native` 是指「編譯這台機器的 CPU」。在 Mac 或 CI 上編、拿到 pod 上跑，如果 pod 的 CPU 不支援編譯機有的指令，程式會直接 `SIGILL`（Illegal instruction）。node 換機型時也可能突然壞掉。

如果確定所有 node 的機型，可以指定一個保守的基準，例如：

```bash
RUSTFLAGS="-C target-cpu=x86-64-v3"   # AVX2；Haswell (2013) 之後的 Intel / Zen 之後的 AMD
RUSTFLAGS="-C target-cpu=neoverse-n1" # Graviton2
```

這個工作的時間大多花在網路協定解碼、記憶體搬移和格式化字串，**向量化的空間不大，預期收益很小（沒實測）**。不確定就維持預設。

### 3.3 glibc，不要直接用 musl

很多人想用 `x86_64-unknown-linux-musl` 做完全靜態的 binary，避開 glibc 版本問題。**這個程式不建議這樣做**：

1. **musl 的 malloc 在多執行緒下很慢。** 每一列都會配置 `Row` 和欄位值，100 萬筆就是幾千萬次配置和釋放，而且 8 個 worker × 3 條執行緒同時在配置。musl 內建的分配器會鎖住競爭，可能把前面優化的效果吃掉一大半。
2. **交叉編譯麻煩：** `oracledb` 的 TLS 依賴 `aws-lc-sys`，gzip 依賴 `libz-sys`，都是 C 函式庫，musl 交叉編譯需要額外的工具鏈。

一定要靜態檔的話：
- 用 [`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild)：`cargo zigbuild --release --target x86_64-unknown-linux-musl`。
- **一定要換分配器**，例如 `mimalloc`：

  ```toml
  [dependencies]
  mimalloc = "0.1"
  ```
  ```rust
  #[global_allocator]
  static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
  ```
- 換完之後要重新跑 benchmark，確認沒有變慢。

### 3.4 glibc 版本：在舊的編、拿到新的跑

glibc 往後相容、不往前相容：在 glibc 2.36 編的 binary 可以在 2.36 以上的系統跑，反過來會出現：

```
/lib/x86_64-linux-gnu/libc.so.6: version `GLIBC_2.38' not found
```

`build-linux.sh` 最後印出的 `requires glibc >= GLIBC_2.34` 就是實際需要的最低版本（雖然在 2.36 上編，但只用到 2.34 的符號）。pod 的 `ldd --version` 必須 **≥ 2.34**：
- Airflow 官方 image（bookworm，2.36）、Ubuntu 22.04（2.35）以上都可以。
- Amazon Linux 2（2.26）、CentOS 7（2.17）**不行**。這種情況用 `cargo zigbuild --target x86_64-unknown-linux-gnu.2.17` 指定較舊的 glibc。

### 3.5 gzip 的 C 依賴

`flate2` 用 zlib（`features = ["zlib"]`）。實測兩種編法結果不一樣：
- **交叉編譯**（在 Mac 上編 amd64）：找不到目標平台的系統 zlib，`libz-sys` 會把內建的 zlib 原始碼**靜態編進去**，執行時不需要 `libz.so.1`。
- **原生編譯**（在 Mac 上編 arm64、在 x86 CI 上編 amd64）：會**動態連結**系統的 `libz.so.1`。Airflow image 有這個函式庫，但精簡過的 image 可能沒有。

預設 `COMPRESS=none` 根本不會用到 gzip。如果想讓兩種編法一致、少一個動態依賴，可以改成純 Rust 的實作：

```toml
flate2 = { version = "1", default-features = false, features = ["zlib-rs"] }
```

---

## 4. 部署後影響效能的設定

### 4.1 CPU limit 決定上限

實測：抽取端處理 100 萬筆約用掉 **2.3 個 core·秒**（user 1.8s + sys 0.45s），不論是否寫入 Doris 都差不多。

| pod CPU limit | 抽取端本身的最快時間（100 萬筆） |
|---|---|
| 1 core | 約 2.3s |
| 2 cores | 約 1.2s |
| 3 cores 以上 | 約 0.8s 以下，通常換成 Oracle 或 Doris 是瓶頸 |

- **CFS throttling：** Kubernetes 的 CPU limit 是用 cgroup 限流。8 個 worker 同時跑，limit 不夠時會被強制暫停，延遲變得很不穩。`requests` 和 `limits` 建議設一樣，或不設 limit。
- **`WORKERS` 要跟著 CPU 調：** 每個 worker 有 3 條執行緒（fetch / 轉 CSV / HTTP），但 HTTP 執行緒大多在等網路。可以從 CPU 數的 2–3 倍開始試（這是起點，沒有在正式環境實測過），同時要看 Oracle 端能承受多少平行連線。本機 8 vCPU 實測 6–12 個 worker 結果差不多。

### 4.2 環境變數

| 變數 | 預設 | 說明 |
|---|---|---|
| `WORKERS` | 1 | 平行數，見上一節 |
| `ARRAY_SIZE` | 10000 | **rust-fast 建議 1000**。每次 Oracle round trip 抓幾筆。太大會讓單批資料變大、管線前後段難以重疊，實測 500–2000 都在 0.93–1.0s |
| `CHUNKS_PER_WORKER` | 4 | ROWID 範圍切成 `WORKERS × 這個值` 段，讓先做完的 worker 去拿下一段 |
| `COMPRESS` | none | `none` / `lz4` / `gz`。同機房不要壓縮；跨機房、走雲端出口、或頻寬計費時用 `lz4`（568 MB → 193 MB） |
| `SDU` | 2097152 | Oracle 網路封包大小上限，實際值由兩端協商。本機量不出差別；高延遲的網路可能有幫助 |
| `ORACLE_DSN_FAST` | `oracle:1521/FREEPDB1?sdu=...` | 正式環境請改成自己的連線字串 |
| `DORIS_LOAD_URL` | `http://doris-be:8040/...` | **必須直接指向 BE**，見 4.3 |
| `SINK` | doris | 設成 `null` 時只讀 Oracle、不寫 Doris，用來量 Oracle 端的上限 |

### 4.3 Doris 連線

- **直接連 BE 的 8040。** 程式自己寫 HTTP chunked（因為 reqwest 會切成 8 KB 的小 chunk，讓 Doris 慢 2–3 倍），沒有處理轉址。指向 FE 8030 的話，FE 回 307 轉址時程式會失敗。目前也不支援 https。
- **多台 BE：** 目前所有 worker 都送同一個 URL，也就是同一台 BE 當協調節點。BE 多台時，把 worker 分散到不同 BE 會更快（目前程式還沒做）。
- **pod 到 BE 的網路：** pod 必須能直連每台 BE 的 8040（不只 FE）。最好在同一個 AZ。

### 4.4 先量兩端的上限

部署到新環境，先量出兩端各自的上限，就知道瓶頸在哪：

```bash
SINK=null WORKERS=8 ARRAY_SIZE=1000 /tmp/bench-rust --fast   # 只讀 Oracle：本機 0.46s
WORKERS=8 ARRAY_SIZE=1000 /tmp/bench-rust --fast             # 全程：本機 0.95s
```

兩者差很多代表 Doris 是瓶頸（BE 數量、CPU、磁碟）。差不多代表 Oracle 或抽取端是瓶頸。

---

## 5. 推上 S3 → pod

### 5.1 會遇到的問題

| 問題 | 原因 | 處理 |
|---|---|---|
| `Permission denied` | S3 不保存 Unix 權限，sync 下來的檔案是 644 | 執行前 `install -m 755` 到 `/tmp` |
| 掛載點 `noexec` | 有些 dags volume 不允許執行 | 同上，複製到 `/tmp` 執行 |
| `Text file busy`、執行到一半壞掉 | sync 不是原子操作，任務執行中檔案被覆蓋 | 檔名帶版本，新版用新檔名，不覆蓋舊檔 |
| DAG 先到、binary 還沒到 | sync 順序不保證 | **先上傳 binary，確認完成後再上傳引用它的 DAG** |
| DAG processor 變慢 | 它會掃 dags 目錄下的檔案 | binary 放 `bin/`，`.airflowignore` 加上 `bin/` |
| 傳錯檔案（Mac 版、錯架構） | 手動上傳 | 上傳前檢查 `file` / `ldd`，附 sha256，執行前驗證 |

### 5.2 上傳流程

```bash
#!/usr/bin/env bash
# 編譯 → 檢查 → 版本化上傳
set -euo pipefail
ARCH=${ARCH:-amd64}                                    # amd64 或 arm64
VER=$(git rev-parse --short HEAD)                      # 用 commit 當版本
BUCKET=s3://<your-dag-bucket>/dags

bench/rust/build-linux.sh "$ARCH"
case $ARCH in amd64) T=x86_64;; arm64) T=aarch64;; esac
OUT=bench/rust/target-linux-$ARCH/$T-unknown-linux-gnu/release/bench

NAME=bench-rust-$VER-$ARCH
shasum -a 256 "$OUT" | awk '{print $1}' > "$OUT.sha256"   # Linux 上用 sha256sum
aws s3 cp "$OUT"        "$BUCKET/bin/$NAME"
aws s3 cp "$OUT.sha256" "$BUCKET/bin/$NAME.sha256"
echo "uploaded $NAME — 再更新 DAG 裡的 BENCH_BIN = \"$NAME\""
```

`dags/.airflowignore`：

```
bin/
```

### 5.3 DAG

```python
from airflow.operators.bash import BashOperator

BENCH_BIN = "bench-rust-c8c9b76-amd64"   # 換版本只改這一行；回滾就改回舊的

oracle_to_doris = BashOperator(
    task_id="oracle_to_doris",
    bash_command=f"""
set -euo pipefail
SRC="{{{{ conf.get('core', 'dags_folder') }}}}/bin/{BENCH_BIN}"
echo "$(cat "$SRC.sha256")  $SRC" | sha256sum -c -      # 確認 sync 完整
BIN=$(mktemp /tmp/bench-rust.XXXXXX)
install -m 755 "$SRC" "$BIN"                            # 補執行權限、避開 noexec 和覆蓋
trap 'rm -f "$BIN"' EXIT
"$BIN" --fast
""",
    env={
        "WORKERS": "8",
        "ARRAY_SIZE": "1000",
        "ORACLE_USER": "{{ conn.oracle_src.login }}",
        "ORACLE_PASSWORD": "{{ conn.oracle_src.password }}",
        "ORACLE_DSN_FAST": "{{ conn.oracle_src.host }}:{{ conn.oracle_src.port }}/{{ conn.oracle_src.schema }}?sdu=2097152",
        "DORIS_LOAD_URL": "http://<doris-be>:8040/api/<db>/<table>/_stream_load",
    },
    append_env=True,   # 保留 pod 原本的 PATH 等環境變數
)
```

- 帳密從 Airflow Connection 帶進來，不要寫在 DAG 裡。
- `mktemp` 讓同一個 pod 上同時跑的多個任務各用各的檔案。

---

## 6. 上正式環境前還要改的地方

目前程式是 benchmark 用的，有幾個地方寫死了：

- [ ] **表名和查詢：** 寫死 `bench_wide`，要改成參數（來源表、目標 db/table、欄位清單）。
- [ ] **label 要可以重試：** 目前 label 是隨機的。改成 `{dag_id}_{run_id}_w{n}` 之類固定的值。Airflow 重試時 Doris 會用 label 去重（同 label 已成功就回 `Label Already Exists`），資料不會重複寫入。
- [ ] **FE 轉址 / https：** 需要的話要補上。
- [ ] **多 BE 分流：** 見 4.3。
- [ ] **Oracle 權限：** ROWID 切割要 `dba_extents`、`dba_objects` 的 SELECT 權限，請 DBA 執行 `sql/oracle_grants.sql`（schema 名稱改成自己的）。
- [ ] **錯誤處理：** 任一 worker 失敗目前整個程式就結束（exit code ≠ 0，Airflow 會標成失敗）。其他 worker 已提交的 Stream Load 不會回滾，靠固定 label 重試補齊。

## 7. 檢查清單

- [ ] `uname -m` 確認架構，`--platform` 對應正確
- [ ] 用 `build-linux.sh` 編譯，輸出的 `requires glibc >= ...` ≤ pod 的 glibc
- [ ] `--release`，沒有 `target-cpu=native`
- [ ] 沒有換成 musl；要換的話一起換 mimalloc 並重測
- [ ] `build-linux.sh` 輸出的 NEEDED 只有 `libgcc_s`、`libc`（原生編譯多一個 `libz`），Machine 是正確的架構
- [ ] 先上傳 binary + sha256，再上傳 DAG
- [ ] `.airflowignore` 有 `bin/`
- [ ] pod CPU limit ≥ 3 cores，或依 CPU 調 `WORKERS`
- [ ] `DORIS_LOAD_URL` 指向 BE 8040，pod 連得到
- [ ] 先用 `SINK=null` 量一次 Oracle 端上限
