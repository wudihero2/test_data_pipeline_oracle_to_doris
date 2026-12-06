# ora2doris：Oracle（OCI thick mode）→ CSV → Doris Stream Load 專用程式

為「舊版 Oracle、只能用 thick mode、文字編碼很怪」的情境寫的單一用途搬資料工具。直接呼叫 OCI（Oracle Call Interface），不經過任何通用 driver。

> 圖文版的「為什麼快、和開源版差在哪、目前效能」：[`report.html`](report.html)

- **支援各種版本的 Oracle client**：只用 Oracle 10g 起就有的 OCI 函式，`libclntsh` 在執行時才 dlopen。實測過 Instant Client **18.5 / 19.19 / 21.12 / 23.26**（x86_64）和 19 / 23（arm64），輸出完全相同。
- **文字直接拿原始 bytes**：client charset 設成和資料庫相同，Oracle 就完全不轉碼。SQL 裡不需要 `UTL_RAW.CAST_TO_RAW`。
  - 取出 bytes 後在 Rust 裡依參數解碼，可以逐欄指定，支援 40 多種編碼和 Oracle charset 名稱。
  - Big5 照 Windows cp950 處理，支援造字對照表。
- **型別**：NUMBER、BINARY_FLOAT/DOUBLE、DATE、TIMESTAMP（含 TZ/LTZ）、CHAR/VARCHAR2、NCHAR/NVARCHAR2、RAW、**CLOB/NCLOB/BLOB/LONG/LONG RAW**、ROWID/UROWID、INTERVAL。
- **比開源 thick driver 快**：和 rust-oracle（ODPI-C）相比：
  - 一般表：端到端快 **2.7 倍**，Oracle 端快 **6.3 倍**，CPU 用量不到一半；
  - LOB 表：快 **4 倍**，CPU 用量約 **1/5**。

```
ora2doris/
├── src/oci.rs          OCI FFI（dlopen）+ 薄包裝：Env/Conn/Stmt/define/fetch
├── src/convert.rs      NUMBER/DATE/TIMESTAMP → 文字；文字解碼（cp950 造字表、CESU-8、encoding_rs）
├── src/engine.rs       每個 worker 的 fetch → format → HTTP 三段 pipeline；欄位取法規劃
├── src/doris.rs        手寫 HTTP/1.1 chunked Stream Load（100-continue、FE redirect、label 冪等）
├── src/config.rs       CLI、ROWID 切分、worker 分配
├── src/main.rs         規劃（charset、describe、extent）+ 啟動 worker + 報告
├── src/bin/ref.rs      對照組：同樣架構但用開源 rust-oracle（ODPI-C），驗證正確性和比較速度
├── src/bin/cp950_dump.rs  輸出整張 cp950 解碼表（和 Python codec 交叉比對用）
├── build-linux.sh      產生 pod 用的 Linux binary（amd64/arm64，交叉編譯）
├── report.html         圖文報告
├── scripts/            dev.sh、bench.sh、doris_ceiling*.sh（Doris 上限實驗）、gen_*/verify_*（正確性驗證）
└── sql/                測試表（Oracle / Doris）
```

## 1. 用法

```bash
export ORA_PASSWORD=... DORIS_PASSWORD=...          # 密碼用環境變數，不要放在命令列（ps 看得到）
ora2doris \
  --dsn db-host:1521/ORCL --user APP \
  --table APP.CUSTOMER \
  --encoding big5 \                                   # VARCHAR2/CHAR/CLOB/LONG 裡存的是 Big5（cp950）
  --col-encoding ADDR_CN=gbk --col-encoding FILE_ID=hex \
  --eudc-map /opt/ora2doris/eudc.txt \                # 公司造字表（可省略）
  --on-delimiter quote \                              # 文字/CLOB 裡可能有換行時用
  --workers 8 \
  --doris-url http://doris-be:8040/api/ods/customer/_stream_load \
  --label customer_{{ ts_nodash }}                    # Airflow：同一次執行重跑時用同一個 label
```

- `--table`：用 ROWID 範圍切成多段並行讀取，需要讀 `sys.dba_extents` / `dba_objects` 的權限（見 `../sql/oracle_grants.sql`），分區表也支援。
- `--sql "SELECT ..."`：任意查詢，但只用一個 worker。
- `--columns "a, b, TO_CHAR(c) c"` / `--where "..."`：限定欄位和條件。
- `--doris-url URL1,URL2,...`：Doris 有多台 BE 時填多個（逗號分隔或重複指定），第 w 個 worker 送到第 `w % N` 台；所有 URL 必須是同一個 db.table。worker 數最好是 BE 台數的倍數。
- `--compress lz4|zstd`：壓縮送給 Doris 的資料（Stream Load 的 `compress_type`）。只有在這台機器到 Doris 之間的網路比較慢時才開（例如 1 GbE、跨機房）；網路夠快時反而更慢，見 `report2.html`。
- `--output null`：只讀 Oracle、不寫 Doris，用來量 Oracle 端的上限。`--output csv:/tmp/x` 會寫成檔案。
- 結束時 stdout 會印出一行 JSON 統計，診斷訊息走 stderr。結束碼：0 成功、1 有 worker 失敗、2 參數錯誤。
- 完整參數請看 `ora2doris --help`，可用的編碼請看 `ora2doris --list-encodings`。

### Airflow（BashOperator）

```python
BashOperator(
    task_id="customer_to_doris",
    bash_command=(
        "install -m 755 /opt/airflow/dags/bin/ora2doris /tmp/ora2doris && "
        "LD_LIBRARY_PATH=/opt/oracle/instantclient_19_19 /tmp/ora2doris "
        "--dsn {{ var.value.ora_dsn }} --user APP --table APP.CUSTOMER --encoding big5 --workers 8 "
        "--doris-url http://doris-be:8040/api/ods/customer/_stream_load "
        "--label customer_{{ ts_nodash }}"
    ),
    env={"ORA_PASSWORD": "{{ var.value.ora_password }}", "DORIS_PASSWORD": "{{ var.value.doris_password }}"},
    append_env=True,
)
```

**重跑是冪等的：** worker *i* 的 label 是 `PREFIX_i`，每個 worker 負責哪幾段 ROWID 範圍是固定算出來的。用同一個 `--label` 重跑時，已經成功的 worker 會在讀 Oracle **之前**就被 Doris 回 `Label Already Exists`，直接跳過；只有失敗的 worker 會重做。

## 2. 字元集與編碼（全部可用參數控制）

| 參數 | 預設 | 作用 |
|---|---|---|
| `--client-charset` | `db` | OCI client 的 charset，用 Oracle 名稱。`db` 表示和資料庫相同，**完全不轉碼**，拿到原始 bytes。設成其他值的話，就由 Oracle 轉成那個 charset，程式再用對應的解碼器解碼 |
| `--nchar-charset` | `AL32UTF8` | NCHAR/NVARCHAR2/NCLOB 的 client charset，在 define 時用 `OCI_ATTR_CHARSET_FORM` 指定 |
| `--encoding` | 依資料庫 charset 自動對應 | CHAR/VARCHAR2/CLOB/LONG/RAW 的 bytes 用什麼解碼 |
| `--col-encoding COL=ENC` | — | 逐欄覆蓋，可以重複給 |
| `--eudc-map FILE` | — | Big5 造字對照表 |
| `--on-invalid` | `replace` | 無法解碼的 bytes：換成 U+FFFD 並計數，或設成 `error` 直接失敗 |
| `--list-encodings` | — | 列出所有可用的編碼名稱 |

**原始 bytes 是怎麼拿出來的：**
- 程式先讀 `NLS_CHARACTERSET`，再把 OCI 環境建成同一個 charset。Oracle 看到兩邊 charset 相同，就不做任何轉換或檢查。
  - 實測：Big5 bytes 存在 AL32UTF8 資料庫裡，也能原樣拿到。
  - 如果改成讓 Oracle 轉碼，同一筆資料會得到 `ORA-29275: partial multibyte character`，或被換成 `?`。
- 把 VARCHAR2 define 成 SQLT_BIN 的做法行不通：OCI 會把字串當十六進位解析，回 ORA-01465。
- SQL 裡寫 `UTL_RAW.CAST_TO_RAW(col)` 也支援，RAW 欄位一樣照 `--encoding` 解碼。真正的二進位資料（BLOB / LONG RAW / RAW）請用 `--col-encoding COL=hex`；BLOB 和 LONG RAW 預設就是 hex。

**資料庫 charset 對應到的預設解碼器：**

| 資料庫 charset | 預設解碼器 |
|---|---|
| AL32UTF8、US7ASCII | UTF-8 |
| **UTF8**（Oracle 舊版的 UTF8，實際上是 CESU-8） | **CESU-8**：emoji 這類超過 U+FFFF 的字元會正確還原 |
| ZHT16BIG5、ZHT16MSWIN950 | cp950 |
| ZHT16HKSCS | big5-hkscs |
| ZHS16GBK | gbk |
| ZHS32GB18030 | gb18030 |
| JA16SJIS / JA16EUC、KO16MSWIN949 | 對應的日文 / 韓文編碼 |
| WE8/EE8/CL8/EL8/TR8/IW8/AR8/BLT8/VN8/TH8 系列 | 對應的 Windows / ISO 編碼 |

- **US7ASCII 的資料庫裡常常存著 Big5：** 請明確給 `--encoding big5`。程式啟動時也會提醒。
- **不支援的編碼：** EUC-TW、EBCDIC。遇到時請用 `--client-charset AL32UTF8`，讓 Oracle 來轉。

**Big5 的兩種解碼方式：**

| `--encoding` | 行為 |
|---|---|
| `big5`、`cp950`、`ms950` | **Windows cp950**：一般字和 Python 的 cp950 完全一致（13,503 個碼逐一比對過）。**造字區**（8140–A0FE、C6A1–C8FE、FA40–FEFE）對到 Unicode 私用區 U+E000–U+F848，和 Windows 的做法一樣，原始碼位可以還原 |
| `big5-hkscs` | WHATWG Big5：造字區會被當成**香港字**，例如 `FA40` 變成 `𠕇`。只有資料真的是 HKSCS 才用這個 |

**造字表** `--eudc-map`（範例在 `scripts/eudc_example.txt`）：每行寫 `FA40 U+2A6D6`、`FA40 2A6D6` 或 `FA40 𪛖`。

## 3. CLOB / LONG / BLOB

- 用 OCI 的 **LOB data interface**：CLOB/NCLOB/LONG 用 `SQLT_LVC` define，BLOB/LONG RAW 用 `SQLT_LVB` define（buffer 開頭 4 bytes 是長度）。
- LOB 和一般欄位一樣一次 array fetch 多筆，**不需要每一列各拿一個 LOB locator 再去 server 讀**。
- 參數：

| 參數 | 預設 | 說明 |
|---|---|---|
| `--lob-max-bytes` | 1 MB | 每個值的上限 |
| `--on-lob-overflow` | `error` | 超過上限時直接失敗；設成 `truncate` 則截斷並計數 |
| `--fetch-buffer-mb` | 64 | 每組 buffer 的大小上限，程式會依此自動降低每次 fetch 的列數。例如 4 個 1 MB 的欄位，一次就抓 21 列 |

- CLOB 裡常有換行、引號或反斜線，請加 `--on-delimiter quote`。
  - 這會讓 Doris 用 `enclose:"`、`escape:\` 解析（需要 Doris 2.1 以上）。
  - 只有含特殊字元的值才會加上引號，其他值不受影響。
  - **注意：** Doris 在沒加引號的欄位裡也會處理 `\`，所以含 `\` 的值也必須加引號。這是實測發現的，已經處理好。

## 4. 架構與優化原理

```
每個 worker = 1 個 Oracle session + 1 個 Stream Load，3 條 thread：

 fetch thread ──(裝滿的 buffer set)──> format thread ──(1 MB CSV block)──> HTTP thread ──> Doris BE
      ^──────────(空的 buffer set)─────────┘   ^──────────(空的 block)──────────┘
```

| 技巧 | 做法 | 為什麼快 |
|---|---|---|
| Array fetch 直接寫進自己的 buffer | `OCIDefineByPos` 把每個欄位綁到我們預先配置的 column-major 陣列（值 + indicator + 長度），一次 `OCIStmtFetch2` 取 N 列 | OCI 把每個值從網路 buffer 複製**一次**到我們的記憶體就結束了。沒有 Row 物件、沒有 String，也不會每個值配置一次記憶體 |
| Buffer 重複使用 + 雙緩衝 | 每個 worker 有 3 組 buffer set 輪流用，每次 fetch 前用 `OCIDefineByPos` 換成另一組 | 穩定運作時完全不配置記憶體；OCI 填 B 組的同時，format thread 在處理 A 組 |
| Schema 預先編譯 | 開始前 describe 一次，就決定好每欄的取法、寫法和解碼器 | 迴圈裡每個值只剩一個小 enum 的 match |
| 用 Oracle 內部格式取值 | NUMBER 用 `SQLT_NUM`（base-100 bytes），DATE 用 `SQLT_DAT`（7 bytes），由我們自己轉成文字 | 精確、不經過 float、不受 NLS 影響 |
| 文字一次 SIMD 掃描 | 每個文字值用 16-byte SIMD（x86_64 SSE2、aarch64 NEON，都是基本指令集）一次檢查「是不是全 ASCII」和「有沒有分隔符號／換行／引號」，乾淨的值直接一次 memcpy | 文字轉換時間 −48%（microbenchmark），真實 pipeline 文字欄的轉換 CPU −32% |
| 文字不轉碼、不配置記憶體 | 拿原始 bytes：ASCII 直接 memcpy；非 ASCII 查表（cp950）或用 encoding_rs，**直接解碼寫進 CSV buffer** | 中間沒有 String 和暫存的 Vec |
| LOB 一起 array fetch | `SQLT_LVC` / `SQLT_LVB` | 沒有 locator 也沒有額外的 round trip |
| ROWID 範圍切分 | 從 `dba_extents` 算出 ROWID 區間，依 block 數平均分給 worker | 每個 session 只掃自己的 extent。用 `id BETWEEN` 切的話，每個 worker 都要掃一次全表 |
| 一個 worker 一個 chunked Stream Load | 1 MB 一個 HTTP chunk，手寫的 HTTP/1.1 | Doris 一邊收資料一邊寫入，和讀 Oracle 重疊進行 |
| SDU 64 KB | EZConnect 的 DSN 自動加上 `(SDU=65535)` | 每個網路封包變大、封包數變少，OCI 解析的開銷少 7% |
| array size 5000（預設） | 每次 fetch 取 5000 列；欄位宣告很寬（例如 LOB）時，會被 `--fetch-buffer-mb` 自動壓低 | 每次 fetch 就是一次網路來回。Oracle 和程式不在同一台機器時，來回次數決定讀取速度（見「6. 效能 → 網路延遲」）。如果 Oracle 就在同一台主機，可以用 `--array-size 256`：buffer 留在 CPU 快取，轉換 CPU 少一半，記憶體也少 |
| `memtable_on_sink_node: true` | Stream Load header | Doris 寫入時間少 26%，BE CPU 少 30% |
| `Expect: 100-continue` | 先等 Doris 回應 header 再開始讀 Oracle | label 重複、權限錯誤這類問題在讀資料前就失敗；FE 的 307 redirect 也能自動跟著轉 |

## 5. 正確性驗證

| 驗證項目 | 方法 | 結果 |
|---|---|---|
| bench_wide（100 萬列 × 30 欄） | 和開源 rust-oracle thick 版**逐 byte 比對** CSV；Doris checksum | 完全相同 |
| enc_test（20 萬列 × 15 欄：Big5、GBK、壞掉的 Big5、造字、UTF-8、NVARCHAR2、CHAR、RAW、NUMBER 極值、DATE 0001/9999、TIMESTAMP(9)、TZ、NULL） | 和 ref 逐 byte 比對；Python（codec + Decimal + python-oracledb）**獨立重算**每一格 | 全部一致 |
| lob_test（20,000 列，620 MB：CLOB 0–300 KB 含換行、`\x01`、`"`、`\`、NCLOB、BLOB）、long_test（5,000 列）、longraw_test（2,000 列） | Python 逐值比對 CSV；載入 Doris 後**每列的 md5** 和 Oracle 比對 | 全部一致 |
| 2 MB 的 CLOB | 預設報錯；`truncate` 會截斷並警告；`--lob-max-bytes 4194304` 可以完整取出 | 都如預期 |
| 各種 client charset（db / ZHT16MSWIN950 / ZHS16GBK / UTF8 / US7ASCII）+ NCHAR | 實際跑過 | 解碼都正確；Oracle 無法表示的字元會由 Oracle 換成 `?` |
| cp950 解碼表 | 所有雙位元組碼和 Python 比對 | 造字區以外完全相同 |
| x86_64 binary + IC 18.5 / 19.19 / 21.12 / 23.26 | 輸出的 md5 | 全部相同 |
| 冪等重跑 | 用同一個 `--label` 再跑一次 | 所有 worker 都跳過 |

**測試時發現並修好的 bug：**
- NUMBER 的 1E-130（`[0x80, …]`）和 9.99E125（指數 byte `0xFF`）原本解錯；
- Doris 的 label 問題；
- 換了 client charset 之後 NCHAR 亂碼（少設 charset form）；
- Oracle `UTF8`（CESU-8）的 emoji 解不出來；
- quote 模式下含 `\` 的值沒有加引號。

## 5.5 資料品質（`test_case.json`：255 個案例 + 7 項對帳）

**執行方式：** `docker build -t ora2doris-test -f docker/Dockerfile.test docker`，然後執行 `docker run --rm --network test_doris_pipeline_pipeline -v "$PWD":/src ora2doris-test python /src/scripts/run_test_cases.py`。原始結果在 `results/test_case_results_ic23.json`、`results/test_case_results_ic19.json` 和 `results/test_case_run_*.log`。

### 結果（Instant Client 23.26 和 19.19 完全相同）

| 類別 | 通過 | 未通過 / 略過 |
|---|---|---|
| NUM 52、FLOAT 23、DATE 19、TS 15、TSTZ 13、TSLTZ 3、INTERVAL 9、NTEXT 7、ENC 22、RAW 3、OTHER 12 | 全部 | — |
| TEXT 50 | 49 | TEXT-040（略過：測試資料庫沒有 MAX_STRING_SIZE=EXTENDED） |
| LOB 27 | 26 | LOB-017（要真的 ZHT16MSWIN950 資料庫才能測） |
| RECON 7 項對帳 | 全部 | — |
| **合計** | **260 / 262** | 剩下兩項是測試環境的限制，雙方都同意答案不用改 |

### 和規格作者對答案的結論

- **TEXT-038：** 規格原本和自己訂的 `n CHAR → VARCHAR(n×4)` 規則矛盾，已改成 plan_error。理由是逐值檢查時，今天的資料放得下，哪天出現一個 4-byte 字元，job 就會在半夜失敗。這也正是工具的預設（`--length-check plan`）。
  - 另外新增 TEXT-048～050，涵蓋 `--length-check value` 模式：10 個中文放進 VARCHAR(30) 成功；10 個 emoji（40 bytes）和 30 bytes 放進 VARCHAR(10) 都 reject。全部通過。
- **default_tool_args** 新增了 `--length-check plan`、`--tz utc`，和工具的預設一致。
- **LOB-017、TEXT-040：** 測試環境做不出來。前者需要 Big5 字元集的資料庫（AL32UTF8 資料庫的 CLOB 存成 UTF-16，寫入時 Big5 bytes 就轉壞了），後者需要 MAX_STRING_SIZE=EXTENDED。
- **規格作者驗證時修掉的答案：** FLOAT-010/022（Oracle 寫入時把 -0 正規化成 +0）、OTHER-003（XMLSERIALIZE 讀表裡的 XMLTYPE 時要加 NO INDENT，否則尾端會多一個換行）。
- **規格作者在真的資料庫上也證實：** 即使開了 strict mode，Doris 仍會把 1/3 存成 0.3333333333、把 1E-130 存成 0，不會報錯，所以這類情況必須由工具自己擋。
- **仍要注意：** 28 個非 AL32UTF8 的案例是把原始 bytes 原樣存進 AL32UTF8 資料庫來模擬的。對工具「拿 bytes → 解碼」這條路徑是等價的，但沒有測到 Oracle 端的轉碼，建議在公司真正的資料庫上再跑一次。

### 測試抓出、並已修好的工具問題

| 問題 | 嚴重度 | 修法 |
|---|---|---|
| format thread 出錯時，HTTP thread 會把已經送出的部分 commit | **高：會留下部分資料** | 管線最後加一個結束訊號，沒收到就直接斷線，Doris 會 abort 這筆交易 |
| 多個 worker 時，一個失敗、其他已經 commit 的資料會留在 Doris（RECON-006） | **高** | 改用 Doris two-phase commit：全部 worker 都 precommit 成功才一起 commit，否則全部 abort |
| 1/3 存進 DECIMAL(38,10) 被四捨五入、1E-130 變成 0、1E125 變成 NULL | **高：靜默改值** | 讀 Doris schema，逐值檢查 scale 和整數位數，裝不下就 reject |
| 2PC commit 後工具立刻結束，下游 task 可能還讀不到資料 | 中 | 等到 label 變成 VISIBLE 才結束 |
| 舊版 client（IC19）讀 23ai 的 JSON 欄位，會被當成 BLOB 輸出 OSON 二進位 hex | **高：靜默錯誤** | `--columns *` 時查 ALL_TAB_COLUMNS，JSON 自動包 JSON_SERIALIZE；BOOLEAN 和 XMLTYPE 也自動轉換 |
| TSTZ 用的是值本身時區的當地時間；named region 因為 client/server 時區檔版本不同，出現 ORA-01805 | 中 | 改在 server 端轉 UTC（SYS_EXTRACT_UTC），用 server 自己的時區檔；轉換後年份超出 1..9999 就 reject |
| EMPTY_CLOB() / EMPTY_BLOB() 變成 NULL（OCI 的 LOB data interface 把空 LOB 回報成 NULL） | 中 | 每個 LOB 欄位多抓一個隱藏的 NOT NULL 旗標 |
| 多 byte 的 CLOB 剛好超過 `--lob-max-bytes` 時，OCI 沒有回報截斷，被切斷的值變成 UTF-8 錯誤；用 replace 模式的話就會被靜默截斷 | **高** | buffer 多留餘量，改看實際長度，超過上限一律報溢位 |
| `iso-8859-1` 被 encoding_rs 當成 windows-1252，0x80 變成 € | 中 | 加入真正的 Latin-1 解碼器；WE8ISO8859P1 也改用它 |
| IOT、空表找不到 extent 就直接失敗 | 低 | 自動改成單一 worker |

### 預設的資料品質行為

- **寫進 Doris 時：** `strict_mode: true`、`max_filter_ratio: 0`、two-phase commit 一律開啟；Doris 只要過濾掉任何一列，整個 job 就失敗。
- **`--doris-fe` 必填：** 依欄位名稱對應、在規劃階段比對型別、逐值檢查都靠它；不要的話必須明確加上 `--no-schema-check`。
- **plan error 的 exit code 是 3，reject 是 1：** 錯誤訊息都會指出欄位名稱和 ROWID（或列號加 ROWID 範圍）。
- **目標是 UNIQUE / AGGREGATE KEY 表時會發出警告**：Doris 會合併相同 key 的列。
- **成本：** 全部開啟後端到端 1.14 秒、關掉 2PC 是 1.09 秒，差距在雜訊範圍內；只讀 Oracle 從 0.339 秒變 0.348 秒（隱藏 ROWID 欄位）。

## 6. 效能

測試環境：同一台 8 核 colima VM 上跑 Oracle 23ai Free、Doris 4.1.5 和程式本身（CPU 共用），8 個 worker。

以下數字都是分段優化後的新預設值，開源版也用同樣的設定（SDU、sink node、array size）：

> **注意：** 本節的數字是在本機（網路延遲接近 0）用 `--array-size 256` 量的。預設值後來改成 5000，原因見下面的「網路延遲」。在本機，5000 和 256 的端到端時間差不多，但記憶體用得比較多。

| 項目 | ora2doris | rust-oracle / ODPI-C thick |
|---|---|---|
| bench_wide 只讀 Oracle（100 萬列、568 MB CSV） | **0.34 s ≈ 295 萬列/s、1.67 GB/s** | 2.13 s（47 萬列/s） |
| bench_wide 端到端寫入 Doris（交錯 5 輪中位數） | **1.09 s ≈ 91 萬列/s、519 MB/s** | 2.93 s |
| lob_test 只讀 Oracle（620 MB，4 個 worker） | **0.32 s、1.95 GB/s** | 1.26 s、0.49 GB/s |
| client CPU（bench_wide） | **1.47 core·s** | 3.37 core·s |
| 記憶體（8 個 worker） | **65 MB** | 106 MB |

### 分段優化

每一段單獨量、單獨優化（交錯多輪取中位數），腳本和原始結果都在 `scripts/`、`results/`：

| 段 | 量法 | 試過的做法 | 結果 | 採用 |
|---|---|---|---|---|
| ① Oracle → OCI | `--output fetch-only`（只抓不轉換），`scripts/seg1_oci.sh` | SDU 64 KB / 2 MB、prefetch、文字改用 SQLT_LVC | **SDU 64 KB：時間 −8%、CPU −7%**（封包變大，OCI 解析的封包數變少）。2 MB 沒有比 64 KB 更好；prefetch 反而變慢；LVC 沒有幫助 | `--sdu 65535` 設為預設 |
| ② 轉 CSV | fetch-only 和 null 的差值，依欄位型別拆開量，`scripts/seg12.sh` | NUMBER 改用兩位數對照表；array size 100–1000 | **array 1000 → 256：轉換 CPU 0.87 → 0.41 core·s**（buffer 留在 CPU 快取裡），記憶體 115 → 65 MB。NUMBER 對照表的差異量不出來 | `--array-size 256` 設為預設（後來因為網路延遲改成 5000，見下方） |
| ③ HTTP 傳送 | chunk 64 KB / 1 MB / 8 MB、Content-Length、分段送 | — | 差異都小於雜訊 | 維持 1 MB |
| ④ Doris 寫入 | 不經過 Oracle，直接灌現成檔案，同時量 BE CPU，`scripts/seg4_doris*.sh` | memtable_on_sink_node、表壓縮 LZ4/ZSTD、bucket 4/8/16、BE flush 並行度、**Arrow 格式** | **`memtable_on_sink_node: true`：Doris 時間 −26%（1.00 → 0.74 s）、BE CPU −30%**。表改 LZ4 −12%，但和 sink node 疊加沒有再變快。Arrow 反而更慢（1.1–1.4 s），因為 Doris 讀 Arrow 花的 CPU 比讀 CSV 還多 | header 預設帶 `memtable_on_sink_node: true` |
| 整體 | 優化前和優化後交錯跑 5 輪，每輪都驗 checksum，`scripts/e2e_before_after.sh` | — | **1.35 s → 1.09 s（−19%）**，74 萬 → 91 萬列/s | — |

### 第二輪：SIMD 與 Doris 表設計（詳見 `report2.html`）

| 項目 | 結果 | 採用 |
|---|---|---|
| 文字 SIMD 一次掃描（`src/simd.rs`） | microbenchmark 7.2 → 3.7 ns/值（−48%）；真實 pipeline 文字欄轉換 CPU 0.22 → 0.15 core·s、全部欄位 0.60 → 0.51 | 採用 |
| NUMBER 向量化（試了 3 種） | 20 lane +70%、8 lane +6%、8 lane + 固定長度寫入 −1%（雜訊）。原本的查表版已經在 7 ns/值 | 不採用，保留純量版 |
| Doris 表：不設排序鍵 + LZ4 | 只灌 Doris：BE CPU −40%；端到端牆鐘 −1%、BE CPU −9% | 建議（建表時決定） |
| Doris 表：RANDOM 分桶 + 不設排序鍵 + `load_to_single_tablet` | 只灌 Doris：−33%；端到端 BE CPU −14% | 建議（沒有點查需求的表） |
| 多台 BE 輪流送（`--doris-url` 填多個） | 每台 BE 限 2 核模擬獨立機器：1 台 4.20 s → 3 台輪流送 2.30 s（−45%），也比 1 台 6 核（2.95 s）快；只加 BE 但全送 BE1 只快 20%，因為接收端的 BE 做最多事 | 新增參數 |
| `--compress lz4/zstd` | 本機網路下端到端反而 +19% / +12%；壓縮率 3–6 倍，只在網路是瓶頸時划算 | 新增參數，預設關閉 |
| 端到端舊版 vs 新版 | 0.997 → 0.969 s（−3%，在雜訊範圍內）；瓶頸仍是 Doris 和同台機器的 CPU 共用 | — |

### 各段和開源版的差異（同樣設定，`scripts/seg_vs_ref.sh`、`results/seg_vs_ref.log`、`results/oracle_server_cpu*.raw`）

| 段 | 指標 | ora2doris | 開源 thick | 倍數 | 差異來源 |
|---|---|---|---|---|---|
| ① Oracle → client | 牆鐘（只抓） | 0.28 s | 1.94 s | 6.9× | 開源版要包 CAST_TO_RAW；同樣的 SQL 時 driver 本身也慢 1.5 倍 |
| ① | client CPU | 1.04 | 1.79 | 1.7× | ODPI-C 每列先組 dpiData，再轉成 Rust 型別 |
| ① | **Oracle server CPU** | **0.70** | **10.66** | **15×** | `UTL_RAW.CAST_TO_RAW` 是 PL/SQL：v$sql 顯示每次執行 0.40 秒 CPU，其中 0.30–0.34 秒是 PL/SQL |
| ② 轉 CSV | client CPU | 0.42 | 1.62 | 3.9× | 開源版每個值配置一次 String / Vec |
| ③④ HTTP + Doris | — | 共用 | 共用 | 1× | 同一個 Doris 模組 |
| 整體 | 端到端 | 1.09 s | 2.93 s | 2.7× | — |

**對照組：** 開源版直接拿字串、不包 CAST_TO_RAW 時是 0.56 s，client CPU 2.93，server CPU 0.67。但只有資料真的是資料庫 charset 時才能這樣拿，編碼怪的資料實務上只能包 CAST_TO_RAW。所以 ora2doris 的優勢分兩部分：driver 本身快 1.5 倍、CPU 少一半；另外靠 charset 直通，省掉 server 端 15 倍的 CPU。

**依欄位型別的 client CPU**（core·s）：

| 欄位 | ① 抓取：ours / 開源 | ② 轉換：ours / 開源 |
|---|---|---|
| 13 個 NUMBER | 0.41 / 0.68 | 0.16 / 0.26 |
| 12 個 VARCHAR2 | 0.53 / 0.86 | 0.16 / 0.56 |
| 2 個 DATE | 0.14 / 0.24 | 0.04 / 0.22 |
| 3 個 TIMESTAMP | 0.21 / 0.28 | 0.06 / 0.44 |

**每段的 client CPU 拆解**（新預設值，100 萬列）：

| 段 | client CPU | 說明 |
|---|---|---|
| ① OCI 抓取 | 1.04 core·s | OCI 內部解析 Oracle 網路協定，已經到極限 |
| ② 轉換 | 0.43 core·s | NUMBER 0.14、VARCHAR2 0.16、TIMESTAMP 0.07、DATE 0.03 |

**還剩下的瓶頸：** Doris 單獨灌要 0.74 s，Oracle 單獨讀要 0.34 s，端到端卻是 1.09 s，因為三方在同一台 8 核 VM 上搶 CPU（Oracle 1.0 + 程式 1.5 + Doris BE 3.6 ≈ 6 core·s）。正式環境三方在不同機器上時，管線的時間會接近最慢的那一段，也就是 Doris 的 0.74 s，約 135 萬列/s。

**Stream Load 是因為一次送太少才慢嗎？不是**（實驗腳本：`scripts/doris_ceiling.sh`、`doris_ceiling2.sh`）：
- **每個 load 的量不小：** 每個 worker 一個 load，一個 load 約 71 MB / 12.5 萬列。
- **Doris 自己就是上限：** 不經過 Oracle、直接拿現成的 CSV 灌 Doris，8 個 load 要 0.9–1.3 s，和我們端到端的 1.2 s 一樣。光 Doris BE 處理這 568 MB 就要 4.5–7.7 core·s 的 CPU。
- **load 數：** 1 個 load 要 2.27 s，8 個最好，16 個反而變慢。
- **chunk 大小和傳輸方式：** 64 KB、1 MB、8 MB 的 chunk，以及 Content-Length、切成 32/64 MB 分段，每種跑 3 輪，彼此的差異都小於雜訊（±0.4 s）。
- **正式環境要更快，要從 Doris 端著手：** 多台 BE（不同 worker 或 pod 指向不同 BE）、bucket 數配合並行度，並讓 Oracle、程式和 Doris 跑在不同的機器上。

### 網路延遲：array size 和 chunk 大小（tc netem 模擬）

本機的 Oracle、Doris 和程式在同一個 VM 裡，網路延遲接近 0，但正式環境不會是這樣。這裡用 Linux 的 `tc netem`，在程式所在容器的對外流量上，依目的地 IP 分別對 Oracle 或 Doris 加延遲。表中的「+X ms」是每次來回多出來的時間。腳本：`scripts/netem_latency.sh`、`scripts/netem_block.sh`；原始結果：`results/netem_latency.log`、`results/netem_block.log`。

**A. 只對 Oracle 加延遲**（bench_wide 100 萬列，`--output null` 只讀不寫）：

| 增加的來回延遲 | 1 worker / array 256 | 1 worker / 1000 | 1 worker / 5000 | 8 worker / 256 | 8 worker / 1000 | 8 worker / 5000 |
|---|---|---|---|---|---|---|
| 0 ms | 1.63 s | 1.16 s | 1.19 s | 0.44 s | 0.42 s | 0.48 s |
| +1 ms | 6.09 s | 2.37 s | 1.42 s | 0.84 s | 0.45 s | 0.47 s |
| +5 ms | 24.13 s | 6.98 s | 2.38 s | 3.22 s | 1.10 s | 0.79 s |
| +20 ms | **85.61 s** | 23.50 s | 6.25 s | 11.72 s | 3.70 s | **1.64 s** |

> 讀取時間 ≈ (列數 ÷ 每次 fetch 的列數) × 來回延遲 ÷ worker 數

- **原因：** OCI 的 array fetch 是一問一答，每一批都要等一次來回。例如 +20 ms、array 256：100 萬 ÷ 256 ≈ 3900 次 × 20 ms ≈ 78 秒，實測 85.6 秒。
- **只多 1 ms 就差很多：** 單一 session、array 256 從 1.6 秒變成 6.1 秒。同機房的來回延遲通常是 0.2～1 ms，跨機房或跨可用區（AZ）是 1～5 ms 以上。
- **沒有 `dba_extents` 權限時只能用 1 個 worker**，這時 array size 的影響最大。
- **預設改成 5000 的原因：** 來回延遲 5 ms 以內時，5000 已經拿回大部分的速度；20 ms 時，100 萬列仍然要 200 次來回（約 4 秒），還想更快就要增加 worker 數。

**B. 只對 Doris 加延遲**（實際寫入、2PC，8 worker、array 256）：

| 增加的來回延遲 | chunk 64 KB | chunk 1 MB | chunk 8 MB |
|---|---|---|---|
| 0 ms | 4.38 s | 2.69 s | 2.67 s |
| +5 ms | 2.94 s | 2.99 s | 2.84 s |
| +20 ms | 3.83 s | 3.44 s | 4.56 s |

資料是單向串流送出，不用每個 chunk 都等回應，只有開始（`Expect: 100-continue`）和 commit 時各多幾次來回，所以延遲對 Doris 端的影響很小，chunk 大小也看不出差異。0 ms 時 64 KB 的 4.38 秒，應該是 TRUNCATE 之後第一次寫入的雜訊。

**C. 對 Doris 加延遲並限制 1 Gbps**（8 worker、array 256，每種跑 2 輪）：「累積多一點再送」有沒有用？

| 每次送出 | 0 ms 延遲 | +20 ms 延遲 | 峰值記憶體 |
|---|---|---|---|
| **1 MB（預設）** | **5.08 / 4.93 s** | **5.68 / 5.68 s** | **104 MB** |
| 8 MB | 5.06 / 5.19 s | 6.18 / 8.67 s | 約 490 MB |
| 32 MB | 5.41 / 5.17 s | 7.00 / 6.00 s | 589 MB |
| 128 MB | 5.78 / 5.40 s | 6.00 / 7.50 s | 589 MB |

- **沒有用：** chunk 越大，Doris 要等越久才拿到第一批資料，網路有時閒置、有時一次塞進一大批，速度不會變快、結果的波動變大，記憶體多了 5～6 倍。1 MB 在兩種情況下都最快、最穩定。
- **頻寬才是瓶頸：** 1 MB 時大約每秒 112 MB 的 CSV，幾乎把 1 Gbps 用滿了。頻寬不夠時，有幫助的是 `--compress lz4`，把 chunk 改大沒有用。

**本機（延遲接近 0）：預設 5000 和 256 的比較**（bench_wide 端到端，8 worker，交錯 3 輪）：

| `--array-size` | 端到端 | 轉換 CPU（所有 worker 加總） | 峰值記憶體 |
|---|---|---|---|
| 256 | 3.13 / 1.84 / 1.73 s | 3.05 / 1.68 / 1.47 s | 102–104 MB |
| 5000 | 2.10 / 1.82 / 2.03 s | 4.55 / 3.07 / 3.52 s | 421–436 MB |

在延遲接近 0 的環境，5000 沒有比較快，轉換 CPU 和記憶體反而比較多（buffer 放不進 CPU 快取）。Oracle 和程式在同一台主機時，可以用 `--array-size 256`。

**怎麼量正式環境的延遲：** 要在**程式實際執行的機器上**量（Airflow worker 或 pod），從自己的電腦量不準。TCP 建立連線剛好要一次來回，很多環境會擋 ping，但連得上 port 就能量：

```bash
python3 - <<'EOF'
import socket, time, statistics
for host, port in [("oracle-host", 1521), ("doris-be", 8040), ("doris-fe", 8030)]:
    ts = []
    for _ in range(20):
        t = time.perf_counter(); socket.create_connection((host, port), timeout=3).close()
        ts.append((time.perf_counter() - t) * 1000); time.sleep(0.1)
    print(f"{host}:{port}  中位數 {statistics.median(ts):.2f} ms  最小 {min(ts):.2f}  最大 {max(ts):.2f}")
EOF
```

也可以用程式本身量：同一張表用 `--workers 1 --output null`，分別跑 `--array-size 256` 和 `5000`。兩次 `oracle_read_s` 的差，除以減少的來回次數（列數/256 − 列數/5000），就是每次來回的實際成本（網路加上 Oracle 處理一次 fetch 的時間）。

### 記憶體

峰值 RSS（`/usr/bin/time`）：

| 情境 | ora2doris | 開源 thick |
|---|---|---|
| 只載入 client 函式庫 + 連線 | 24 MB | — |
| **一般表，8 個 worker，目前預設 array 5000**（bench_wide 每列 2.8 KB，實測 3 輪） | **421–436 MB** | — |
| 一般表，8 個 worker，`--array-size 256`（同一版程式、同一次實測） | 102–104 MB | — |
| 一般表，8 個 worker，array 256（較早的版本） | 65 MB | 106 MB（同設定） |
| 一般表，1 / 4 / 8 / 16 個 worker，舊 array 1000 | 35 / 70 / 115 / 209 MB | 8 個 worker：257 MB |
| LOB 表，8 個 worker（預設） | **233 MB** | 580 MB |
| LOB 表，8 個 worker，`--fetch-buffer-mb 16` | 148 MB | — |
| LOB 表，8 個 worker，`--lob-max-bytes 8MB` | 515 MB | — |
| 一般表，8 個 worker，array-size 5000（不建議，沒有變快） | 405 MB | — |

- **用量組成：**
  - 固定約 24 MB；
  - 每個 worker：3 組 fetch buffer（3 × 每次 fetch 的列數 × 每列寬度），加上約 12 MB（輪流使用的 1 MB CSV block 和 OCI session）。
  - 每列寬度是各欄**宣告的最大長度**加總（每欄再加 4 bytes），不是實際資料的長度。例如 `VARCHAR2(4000)` 每列都會預留 4000 bytes。啟動時 log 會逐欄印出 `fetch N B`，也會印出實際的 `N rows per fetch`。
  - 例：bench_wide 每列 2797 B × 5000 列 × 3 組 ≈ 40 MB，每個 worker 約 52 MB，8 個 worker 約 440 MB，和實測一致。
- **和表的大小無關：** buffer 會重複使用，不會把整張表放進記憶體。
- **LOB 表：**
  - 每組 buffer 最多佔用 `--fetch-buffer-mb`。
  - Linux 只把真正寫到的部分算進記憶體，所以實測遠低於上限。
  - 最壞情況：24 MB + worker 數 × 3 × fetch-buffer-mb。
- **Pod 記憶體上限建議：**
  - 一般表：30 MB + worker 數 × (3 × 每次列數 × 每列寬度 + 20 MB)。預設 array 5000 時，每列 1 KB 約每個 worker 35 MB、3 KB 約 65 MB。
  - 記憶體吃緊時，用 `--array-size 1000`～`2000`：延遲 1 ms 左右時，速度和 5000 差不多（見上面的表 A）。
  - 有 LOB 的表：30 MB + worker 數 × (3 × fetch-buffer-mb + 20 MB)。

**省下的記憶體拿來累積多一點再送，有沒有用？沒有**（`scripts/accumulate.sh`，結果在 `results/accumulate.log`，3 輪中位數）：

| `--block-size`（每次送出的大小） | 端到端 | 峰值記憶體 |
|---|---|---|
| **1 MB（預設）** | **1.44 s** | **129 MB** |
| 8 MB | 1.54 s | 235 MB |
| 32 MB | 1.36 s | 551 MB |
| 128 MB（大於每個 worker 的全部輸出，等於全部累積完才送） | 1.68 s | 616 MB |

- **為什麼沒用：** 每個 worker 本來就只開一個 Stream Load、一路串流送到底，「累積」只會改變每次送出的大小。
- **代價：** Doris 要等資料累積完才能開始處理，記憶體增加 2–5 倍，速度沒有變快。全部累積完才送的設定最慢，因為讀 Oracle 和寫 Doris 無法重疊進行。
- **省下的記憶體比較值得拿來：**
  - 同一個 pod 同時跑更多張表或更多 worker；
  - LOB 表調高 `--lob-max-bytes`；
  - 把 pod 開小一點。

**worker 數（新預設、端到端）：** 6 個 1.12 s、**8 個 1.09 s**、12 個 1.19 s。8 個最好；正式環境請依 CPU 數和 Doris BE 數調整 `--workers`。

## 7. Doris 注意事項

- **`group_commit: off_mode` 的意思是「關閉 group commit」**：走一般的交易式 load，不會因此掉資料。為什麼一定要帶這個 header，看 Doris 4.1.5 的原始碼（`be/src/service/http/action/stream_load.cpp`）就清楚了：

  ```cpp
  ctx->label = req->header(HTTP_LABEL_KEY);
  Status st = _handle_group_commit(req, ctx);
  if (!ctx->group_commit && ctx->label.empty()) ctx->label = generate_uuid_string();
  // _handle_group_commit：
  if (iequal(group_commit_header, OFF_MODE)) { ctx->group_commit = false; return Status::OK(); }  // label 保留
  // _can_group_commit（只有沒帶這個 header 時才會走到這裡）：
  if (is_chunk) { ctx->label = ""; }   // chunked 傳輸 → label 被清空 → 換成隨機 UUID
  ```

  - **不帶這個 header：** chunked 傳輸的 label 會被清掉，Airflow 重跑時資料就會重複寫入。
  - **帶 `off_mode`：** 直接 return，label 保留，也不會走 group commit。
  - 你們其他用 chunked 方式做 Stream Load 的程式，也請加上這個 header。
- **`memtable_on_sink_node: true`（預設帶上）**：讓接收資料的 BE 直接組 memtable，省掉一次內部資料搬移。實測 Doris 時間少 26%、BE CPU 少 30%。Doris 2.1 以上才支援，舊版會忽略這個 header；要關掉可以用 `--header memtable_on_sink_node:false`。
- **建表建議**：`"compression" = "LZ4"` 比預設值少 12% 寫入時間，代價是儲存空間稍大，看你們的取捨。只當資料落地用、沒有依 key 範圍查詢需求的 ODS 表，可以再加 `"enable_duplicate_without_keys_by_default" = "true"`（不排序），或 `DISTRIBUTED BY RANDOM` 加 header `load_to_single_tablet:true`，BE CPU 可再少 9–14%（見 `report2.html`）。也試過 Arrow 格式，比 CSV 慢，所以不採用。
- **Oracle 連線數**：每次執行會開「worker 數 + 1」條 session，非 AL32UTF8 的情況是「+ 2」。DBA 設的 sessions/processes 上限要算進去。如果超過上限，或連續快速執行，會出現 `ORA-12516`。
- **Stream Load 的 timeout（大表一定要看）：** ora2doris 每個 worker 只開一個 Stream Load，從頭開到整張表讀完，所以一個 load 的時間大約等於整個 job 的時間。有三個 FE 設定（下面是 Doris 4.1.5 的預設值；舊版可能比較小，請用 `ADMIN SHOW FRONTEND CONFIG LIKE '%timeout_second%';` 查）：

  | FE 設定 | 4.1.5 預設 | 意思 |
  |---|---|---|
  | `stream_load_default_timeout_second` | 259200（3 天） | 沒帶 `timeout` header 時使用的 timeout |
  | `max_stream_load_timeout_second` | 259200（3 天） | `timeout` header 能設的上限，超過會被拒絕 |
  | `stream_load_default_precommit_timeout_second` | 3600（1 小時） | 2PC 模式下，precommit 之後最多能等多久才 commit |

  - 用 `--header timeout:N` 設定，N 大約是預估總時間的 2～3 倍。
  - **2PC 的 1 小時：** 最快的 worker 會先 precommit，然後等最慢的 worker 跑完才一起 commit。如果兩者的完成時間差超過 1 小時，先 precommit 的 transaction 可能已經被 Doris abort，最後 commit 會失敗。大表跑超過 1 小時的話，請 Doris 管理員把這個值調到大於整個 job 的時間（這個設定只能在 FE 改，不能用 header 改）。這個逾時行為是依設定名稱判斷的，還沒有實際驗證。
  - **不要用「累積到某個時間或大小才送」來避開 timeout：** timeout 限制的是一個 load 從開始到結束的時間，跟每次送多少資料無關。改成累積再送，讀 Oracle 和寫 Doris 就會變成輪流做事、記憶體變大、背壓也會失效。表 C 和 `results/accumulate.log` 都量過，不會變快。
- **每跑一次，每個 tablet 多幾個版本：** 每個 commit 的 load，會在它寫到的每個 tablet 各產生 1 個版本，跟資料量和 chunk 數無關。所以每跑一次，每個 tablet 多出「worker 數」個版本（實測：TRUNCATE 之後用 8 個 worker 載入一次，8 個 tablet 都是 `Version 9`，也就是從 1 增加了 8）。2PC 不會增加版本數。如果改成每隔一段時間就開一個新的 load，版本數會乘上 load 數，compaction 的壓力也會跟著變大。同一張表跑得很頻繁時（例如每 15 分鐘一次），要確認 compaction 跟得上。
- **`--doris-url` 可以填 FE（8030）：** 程式會跟著 307 跳到 BE。但直接填 BE 的 8040 少一次轉跳。
- **超過 Doris 型別範圍的值：** 在非 strict mode 下 Doris 會存成 NULL。需要的話加 `--header strict_mode:true`，讓載入直接失敗。

## 8. 建置與部署

```bash
./build-linux.sh amd64    # 一般 x86_64 node，約 1 分鐘，產出 target-linux-amd64/.../ora2doris（1 MB）
./build-linux.sh arm64    # ARM node
```

- binary 只依賴 `libc.so.6`、`libgcc_s.so.1`，需要 glibc ≥ 2.34。
- 執行時需要 Instant Client：用 `LD_LIBRARY_PATH` 指到它的目錄，或用 `OCI_LIB=/path/libclntsh.so` 直接指定。舊版 client 還需要 `libaio1`。
  - basic-lite 只認得 US7ASCII、WE8ISO8859P1、WE8MSWIN1252、UTF8、AL32UTF8 等少數 charset。
  - 資料庫是 ZHT16BIG5、ZHT16MSWIN950 這類 charset 時，要用完整的 basic。
- **不知道公司的 Oracle 是哪一版的話：** 先用 **Instant Client 19**，它可以連 11.2 以上的資料庫。連上後程式第一行會印出 server 的版本。如果是 10g 以前的版本，要改用 11.2 或 12.1 的 client，而這兩版現在需要用 Oracle 帳號登入才能下載。

  | Instant Client | 可連的資料庫版本（以 Oracle Doc ID 207303.1 為準） |
  |---|---|
  | 23 | 19c 以上 |
  | 21 | 12.1 以上 |
  | 19 / 18 | 11.2 以上 |
  | 12.1 / 11.2 | 10g、9i |

- **還沒有連過真正的舊版資料庫：** 本機 Mac 上，Oracle 11g XE 在 x86 模擬下無法啟動（`ORA-00443: PMON did not start`）。
- 推到 S3、再同步到 pod 的注意事項請看 `../docs/BUILD_AND_DEPLOY.md`。

### 不能 git clone 時：每個專案貼一個檔案

公司環境不能 clone GitHub 的話，不用一個檔案一個檔案複製。`../tools/paste_bundle.py` 會把每個專案的原始碼各打包成**一個純文字的 shell script**，放在 `../dist/`：

| 檔案 | 內容 | 大約大小 |
|---|---|---|
| `dist/ora2doris.sh` | ora2doris（含 `tools/paste_bundle.py`） | 450 KB |
| `dist/oradq.sh` | oradq | 240 KB |
| `dist/cdc-console.sh` | cdc-console（Doris Loader） | 810 KB |

oradq 和 cdc-console 編譯時要用到旁邊的 `ora2doris` 目錄（Cargo 的 path 相依，cdc-console 不開 oracle 功能也一樣），所以要用它們的話，**同一個目錄也要解 `ora2doris.sh`**；沒解的話，解完會印出提醒。

每個檔案都是一段可以直接閱讀的 heredoc，最後會用 SHA-256 檢查每個檔案；只要貼的過程漏掉或改到任何一個字元，就會失敗並告訴你是哪個檔案。

```bash
# 在這邊產生（commit 後 push，就能在 GitHub 網頁上打開）
python3 tools/paste_bundle.py                    # 三個專案各一個檔
python3 tools/paste_bundle.py cdc-console        # 只產生某一個
python3 tools/paste_bundle.py --no-tests         # 不含測試資料和測試腳本
python3 tools/paste_bundle.py --max-kb 200       # 太大貼不進去時，每個再切成好幾份
python3 tools/paste_bundle.py --since <commit>   # 只打包某個 commit 之後改過的檔案（刪掉的檔案也會刪）
```

在公司那邊：

1. 在 GitHub 網頁上打開 `dist/ora2doris.sh`，按 **Raw**，全選、複製。
2. 貼到編輯器，存成 `ora2doris.sh`。需要 oradq 或 cdc-console 的話，對 `dist/oradq.sh`、`dist/cdc-console.sh` 做一樣的事。
3. 在同一個目錄執行 `bash ora2doris.sh 目標目錄`（再 `bash cdc-console.sh 目標目錄`），每個都看到 `OK: N file(s) written and verified` 就完成了。

- 解開時會覆蓋同路徑的檔案。如果公司那份有自己改過，先解到新的目錄，再用 `diff -r` 比對。
- 編譯還需要從 crates.io 下載相依套件（`Cargo.lock` 已經鎖定版本）。如果公司連不到 crates.io，要用公司內部的鏡像（Artifactory、Nexus 等），或直接帶編譯好的 binary 過去。

### 開發 / 測試

```bash
docker build -t ora2doris-dev -f docker/Dockerfile.dev docker    # Rust + Instant Client 19、23（arm64）
scripts/dev.sh 'cargo build --release --bins --features reference && cargo test --release --lib'
scripts/bench.sh 3 8                                                # 4 種實作輪流跑，附 Doris checksum
```

## 9. 限制：適合抓哪些表

| 情況 | 狀態 | 說明 / 做法 |
|---|---|---|
| 一般表、分區表（含子分區） | ✅ | 依 ROWID 範圍平行讀，需要 dba_extents / dba_objects 的 SELECT 權限 |
| IOT、空表 | ✅ 自動單一 worker | 找不到 table extent 時自動改成不切分 |
| view、外部表、DB link 遠端表 | ⚠️ 只能單一 worker | 改用 `--sql` |
| 沒有 dba_extents 權限 | ⚠️ 只能單一 worker | 請 DBA 給權限（`../sql/oracle_grants.sql`）或改用 `--sql` |
| NUMBER、FLOAT、BINARY_*、DATE、TIMESTAMP（含 TZ/LTZ）、CHAR/VARCHAR2、NCHAR/NVARCHAR2、RAW、ROWID、INTERVAL | ✅ | — |
| CLOB、NCLOB、BLOB、LONG、LONG RAW | ✅ | 每個值上限由 `--lob-max-bytes` 控制（預設 1 MB，最大 2 GB）；有換行的文字請加 `--on-delimiter quote` |
| XMLTYPE、物件型別、VARRAY、巢狀表、SDO_GEOMETRY | ⚠️ 先轉換 | 在 `--columns` 裡轉成文字（XMLSERIALIZE、JSON 函式、SDO_UTIL.TO_WKTGEOMETRY） |
| BFILE | ❌ | 不支援 |
| 西元前的日期、轉 UTC 後超出 1..9999 年 | ❌ reject | Doris DATETIME 存不了，整個 job 失敗，錯誤訊息指出欄位和 ROWID |
| TIMESTAMP WITH [LOCAL] TIME ZONE | ✅ | 預設轉 UTC（`--columns *` 時在 server 端用 SYS_EXTRACT_UTC）；`--tz keep` 則保留原值時區的當地時間 |
| JSON、BOOLEAN、XMLTYPE | ✅（`--columns *` 時） | 自動轉換成 JSON_SERIALIZE、1/0、XMLSERIALIZE NO INDENT；自訂 `--columns` 時要自己轉換 |
| EMPTY_CLOB() / EMPTY_BLOB() | ✅（`--columns *` 時） | 輸出空字串，不是 NULL；自訂 `--columns` 時會變成 NULL |
| **抓取期間表還在被寫入** | ⚠️ | 各 worker 的查詢時間點不同，不是同一個快照；有 row movement 的分區表可能重複或漏抓。之後可以加 `AS OF SCN`（需要 FLASHBACK 權限和足夠的 undo） |
| EUC-TW、EBCDIC 編碼 | ⚠️ | 用 `--client-charset AL32UTF8` 讓 Oracle 轉碼 |
| 文字剛好是 `\N` | ⚠️ | error / replace 模式下 Doris 會當成 NULL；quote 模式沒問題 |
| Oracle 連線數 | ⚠️ | 每次執行開「worker 數 + 1」條 session（非 AL32UTF8 時是 + 2），超過上限會出現 ORA-12516 |
| Doris 單一 load | ✅ | 4.1.5 上限 100 GB（`streaming_load_max_mb`）、逾時 3 天 |
| Doris 版本 | ✅ | 2.1 以上最好：memtable_on_sink_node 和 enclose/escape 需要 2.1 以上 |

實測環境：Instant Client 18.5 / 19.19 / 21.12 / 23.26 連 Oracle 23ai Free，以及 Doris 4.1.5。還沒有連過真正的舊版資料庫。
