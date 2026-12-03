# oradq：Oracle 與 Doris 逐筆比對（依主鍵）

給 Airflow DAG 定期呼叫的資料品質檢查程式。它比對 Oracle 表和 Doris 裡的副本，依主鍵把每一筆、每一欄對起來，找出四種差異：

| 類型 | 意思 |
|---|---|
| `MISSING_IN_DORIS` | Oracle 有、Doris 沒有 |
| `EXTRA_IN_DORIS` | Doris 有、Oracle 沒有 |
| `DUPLICATE_IN_DORIS` | Doris 裡同一個主鍵有多筆（例如重複載入） |
| `VALUE_DIFF` | 兩邊都有，但某些欄位的值不同（列出欄位和兩邊的值） |

**結束碼：** 0 = 沒有差異，1 = 有差異，2 = 參數錯誤，3 = 執行失敗。DAG 用結束碼決定成功或失敗。

## 原理：為什麼十億筆也不用把資料搬出來

直覺的作法是兩邊各撈全表，在程式裡逐筆比。但十億筆、每筆 570 bytes 的表，每邊要搬 **570 GB**：

- 走 1 Gbps 網路，每邊要 76 分鐘；
- Doris 的 MySQL 協定是單連線、文字格式。本機實測撈 100 萬筆要 5.9 秒，換算十億筆約 98 分鐘。

oradq 不搬資料，而是**讓兩個資料庫各自算「指紋」，只傳指紋回來比**：

```
         Oracle                                     Doris
  每筆 → 規範化文字 → MD5                     每筆 → 規範化文字 → MD5
  依主鍵分成 4096 段，每段回傳：               同樣分段，每段回傳：
    (筆數, MD5 前 64 bits 的總和)                (筆數, MD5 前 64 bits 的總和)
              \                                   /
               └──── oradq：4096 段逐段對 ────────┘
                     相同 → 這段 25 萬筆全部一致，跳過
                     不同 → 只把這段切成 16 小段再算一次
                            小到 2 萬筆以內 → 才撈這段的明細逐筆比
```

- **網路上只有數字：** 每段只傳 3 個數字。4096 段約 100 KB，和表多大無關。
- **計算在資料庫裡平行進行：**
  - Oracle 用多個 session 依 ROWID 範圍分工（`--workers`），或用 `PARALLEL` hint；
  - Doris 本來就是 MPP，每台 BE 各算自己的 tablet。
- **只撈有問題的地方：** 差異通常集中在少數幾段。逐層切下去，最後只撈幾段、幾千筆。
- **用加總，所以和順序無關：** 兩邊不必排序，也不必對齊讀取的時間點。加總時任一筆、任一欄有一個 bit 不同，這段的總和就不同。兩段資料不同卻總和相同的機率約 2⁻⁶⁴。

**「撈 Oracle 不會很慢嗎？」** Oracle 一樣要掃整張表，這個成本省不掉。但掃描發生在 Oracle 內部，不用把每筆轉成網路封包、經過 OCI 送出來。代價是 Oracle 的 CPU：每筆要做 TO_CHAR 和 MD5。

本機實測（bench_wide，100 萬筆、30 欄）：

| Oracle session 數 | 1 | 2 | 4 | 8 |
|---|---|---|---|---|
| Oracle 端耗時 | 5.6 s | 3.0 s | 1.5 s | 1.2 s |
| 整體耗時 | 5.8 s | 3.2 s | 1.6 s | 1.3 s |

- Doris 端約 1 秒，而且和 Oracle 同時進行。
- 換算十億筆，每個 Oracle session 約 18 萬筆/秒：1 個 session 約 90 分鐘，8 個約 12～20 分鐘，實際取決於公司 Oracle 的 CPU。
- 若是線上 OLTP 庫，用 `--workers` 控制同時佔用幾顆 CPU，並排在離峰時段跑。

**兩邊算出一樣的 MD5，是怎麼辦到的：** 每個值在兩邊的 SQL 裡都轉成同一種「規範化 UTF-8 文字」。規範化的規則以 Doris 欄位型別為準：

| Doris 型別 | 規範化文字 | Oracle 端 | Doris 端 |
|---|---|---|---|
| 整數 | `123` | `TO_CHAR(x,'TM9')` | `CAST(x AS STRING)` |
| DECIMAL(p,s) | 固定 s 位小數 | `TO_CHAR(x,'FM990.00')` | `CAST(x AS STRING)` |
| DATETIME(n) | `YYYY-MM-DD HH:MI:SS.ffffff` | `TO_CHAR(x,'... FF6')` | `CAST(x AS STRING)` |
| VARCHAR | UTF-8 文字 | 非 UTF-8 的資料庫用 `CONVERT(x,'AL32UTF8')` | 原值 |
| NULL | `N`；有值則在前面加 `V` | — | — |

- **Oracle 的值超出 Doris 能存的範圍**（小數位數太多、時間的精度更細、DATE 帶有時間）時，Oracle 端會在規範化文字後面加上 `!`，所以這種差異也一定會被抓到。
- **MD5 的實作**：Oracle 12c 以上用 `STANDARD_HASH`，11g 用 `DBMS_OBFUSCATION_TOOLKIT.MD5`；Doris 用 `md5()`。
- **主鍵是單一整數時**，直接用主鍵值分段，所以下鑽時 Oracle 能走主鍵索引。其他主鍵（複合鍵、文字鍵）用主鍵的 MD5 分段。

### 非整數主鍵：Oracle 只掃 2 次全表

用主鍵 MD5 分段時，同一段的主鍵散在整張表各處，條件 `FLOOR(主鍵MD5/寬度) IN (...)` 用不到索引。所以如果像整數主鍵一樣「一層一層切下去、最後撈這幾段的明細、重查再撈一次」，**每一步都是一次全表掃描**，十億筆會掃 4～5 次。

非整數主鍵改成：

```
1. 第 0 層（全表掃描第 1 次）
     依表的統計資訊自動分段，約每 1000 筆一段（4096 ～ 1048576 段）
     每段回傳 (筆數, 指紋總和)，找出不同的段
2. 主鍵掃描（全表掃描第 2 次）
     只對不同的段，兩邊各回傳「每筆的主鍵 + 該筆指紋」，不回傳整筆
     在 oradq 裡依主鍵對照指紋 → 得到真正不同的主鍵（通常只有幾筆）
3. 撈明細、重查：用這些主鍵查
     Oracle：(A, B) IN ((...), (...))  → INLIST ITERATOR + INDEX UNIQUE SCAN
     Doris ：每欄 IN 縮小範圍 + 精確條件 → short key 索引
```

- 不同的段加起來超過 `--key-scan-rows`（預設 100 萬筆）時，才先往下切一層，這會多一次全表掃描。
- Oracle 端「只取這些段」的條件，段數多時改用 `IN (SELECT column_value FROM TABLE(sys.ODCINUMBERLIST(...)))`：Oracle 會做 hash semi join，每筆只查一次。若寫成 1000 個值的 `IN` list，每筆要逐一比對，本機實測全表掃描的 CPU 會變成 7 倍。`sys.ODCINUMBERLIST` 是內建型別，不需要額外權限。
- 主鍵有 NULL 的列（只可能出現在 Doris），或主鍵沒辦法寫成常數時，退回原本「依段撈明細」的作法（會多掃全表），報表會註明。
- 報表的 `oracle  N full table scan(s)` 是這次 Oracle 全表掃描的次數。

**逐筆比對用的是載入時的同一套轉換：** 撈明細時，Oracle 端呼叫 ora2doris 的讀取程式，包括它的編碼解碼、造字表和數字/日期轉文字。所以比對的是 ora2doris 當初送進 Doris 的那段文字，不是 Oracle 自己轉的。

- 若某個值 ora2doris 轉不了（載入時本來就會被拒絕），那幾段改用 SQL 算的每欄 MD5 比對，結果通常是 `MISSING_IN_DORIS`。
- 若 Oracle 自己轉不了某些文字（ORA-12703，例如 Big5 只剩半個字），雜湊階段就不在 SQL 裡轉碼，含非 ASCII 字元的列改由逐筆比對處理。

**正在寫入的表：** 掃描期間 Oracle 剛改、還沒同步到 Doris 的列，第一次一定不一致。oradq 會在 `--recheck-delay` 秒後再撈一次比對，兩次都不一致才算差異，報表裡會列出「重查後消失」的筆數。重查時，整數主鍵撈同樣的主鍵範圍（走索引），其他主鍵撈同樣的那幾個主鍵（走索引），都不會再掃全表。

## 抽樣模式（`--sample N`）：不掃全表

完整比對還是要讓 Oracle 掃過整張表。只想定期抽查時，用 `--sample N`。它不做分段，流程如下：

1. **抽主鍵**：
   - Oracle 用 `SAMPLE BLOCK` 只讀被抽到的資料區塊（block），隨機抽 N 個主鍵；
   - Doris 用 `rand()` 隨機抽 N 個主鍵。
2. **用主鍵查回來**：兩邊抽到的主鍵合併後，到兩邊各用主鍵查一次（Oracle 走主鍵索引），算出每一筆的指紋。
3. **比對指紋**：指紋相同就算一致。指紋不同、某一邊沒有、或 Doris 同一主鍵有多筆，才逐筆比對，並照常重查。

兩個方向各自抓得到不同的問題：

- 從 Oracle 抽，才找得到「Doris 少了」的列；
- 從 Doris 抽，才找得到「Doris 多出來」的列；
- 值不同、重複，兩個方向都找得到。

報表會估算整張表的差異比例和 95% 信賴上限。例如抽 19 萬個主鍵都一致，代表差異比例「很可能低於 0.0016%」。

- **要抓到比例 p 的差異，大約需要抽 3/p 個主鍵。** 例如要抓萬分之一的差異，約需 3 萬個。
- 抽樣不能保證每一筆都一致；要保證，就跑完整比對。

本機實測（bench_wide 100 萬筆，各抽 10 萬，合計約 19 萬個主鍵，8 個 session）：

| 主鍵 | 耗時 |
|---|---|
| 單欄 | 3.1 s |
| 兩欄複合 | 4.0 s |

主鍵在兩邊互查時的處理（原則：轉換常數，不轉換欄位，主鍵索引才用得上）：

- **Oracle 用 bind 變數**：SQL 固定是 `WHERE k IN (TO_NUMBER(:1), ...)`，每批 500 個主鍵，最後一批不足時用最後一個主鍵補滿，所以整次執行只會產生一個 cursor，不會每批都硬解析、塞滿 shared pool。型別轉換只套在 bind 值上：`TO_NUMBER`、`TO_DATE`、`TO_TIMESTAMP`、`CAST(.. AS TIMESTAMP WITH LOCAL TIME ZONE)`。DB 字集標錯時（US7ASCII 存 Big5），連線改用資料庫本身的字集，bind 值以 UTF-8 bytes 原樣送進去，再在 SQL 裡用 `CONVERT(:1, 'ZHT16MSWIN950', 'AL32UTF8')` 轉換。只有非 Unicode 資料庫裡的 NVARCHAR2 主鍵改用常數（`UNISTR`）。
- **Doris 用常數**，並先 `CAST` 成欄位的型別。每個查詢最多 1000 個值：超過 Doris 的 `max_pushdown_conditions_per_column`（1024）就不會走 short key 索引。

以下是原本「常數版」的各型別處理，Oracle 只在無法用 bind 時才用：

- **數字**：直接寫成數值常數。
- **日期、時間**：Oracle 用 `TO_DATE` / `TO_TIMESTAMP`，所以主鍵索引仍然有效；含時區的值比對 UTC。
- **文字**：Oracle 端把值匯出成 UTF-8 bytes 的 hex。查回 Oracle 時，用 `UTL_RAW.CAST_TO_VARCHAR2(HEXTORAW(..))` 組出 SQL 常數，必要時先用 `UTL_RAW.CONVERT` 轉回資料庫字集。這樣 SQL 本身是純 ASCII，不受 client 字集影響，Big5 或 US7ASCII 裡存 Big5 的資料庫也能用。
- **Doris 的複合主鍵**：Doris 不支援 `(a,b) IN (...)`，查詢時先用各欄的 `IN` 縮小範圍，逐筆比對時才用精確條件。

| 參數 | 預設 | 作用 |
|---|---|---|
| `--sample N` | 0（不抽樣） | 每邊抽 N 個主鍵 |
| `--sample-from S` | both | both / oracle / doris |
| `--sample-method M` | block | Oracle 端抽樣方式。block 只讀被抽到的資料區塊，但同一區塊的列會一起被抽中；row 是均勻抽樣，但要讀過每個區塊 |
| `--seed N` | 時間 | 同一個 seed 會抽到同一批 Oracle 資料 |
| `--show-plans` | | 印出兩邊的執行計畫：Oracle 用 EXPLAIN PLAN；Doris 用 EXPLAIN，並附上實際執行一次查主鍵時的掃描統計（讀了幾個 tablet、short key 索引過濾掉多少筆） |

## 用法

```bash
export ORA_PASSWORD=... DORIS_PASSWORD=...        # 密碼不要放在命令列
oradq --dsn db-host:1521/ORCL --user app --table APP.ORDERS \
      --doris-host doris-fe --doris-table dw.orders \
      --workers 8 --result-db dq --create-result-tables
```

只比一段時間窗（增量）：兩邊各寫自己的 SQL，必須選出同一批資料。

```bash
oradq ... --oracle-where "t.UPDATED_AT >= TRUNC(SYSDATE) - 1" \
          --doris-where "t.updated_at >= DATE_SUB(CURDATE(), INTERVAL 1 DAY)"
```

當初載入時用了哪些解碼參數（`--encoding big5`、`--eudc-map`、`--col-encoding` 等），這裡也要給一樣的。`oradq --help` 會列出所有參數。

| 參數 | 預設 | 作用 |
|---|---|---|
| `--workers N` | 4 | Oracle 全表掃描用幾個 session，依 ROWID 範圍分工。需要 `SELECT` sys.dba_extents/dba_objects 的權限（和 ora2doris 相同），沒有權限就只用 1 個 |
| `--oracle-parallel N` | 0 | 加 `PARALLEL(t N)` hint；沒有 dba_extents 權限時的替代方案 |
| `--segments N` | 自動 | 第一層分幾段。整數主鍵 4096；其他主鍵依統計資訊約每 1000 筆一段（4096 ～ 1048576） |
| `--key-scan-rows N` | 1,000,000 | 非整數主鍵：不同的段合計不超過這個筆數，就直接做主鍵掃描；超過才再切一層（多一次全表掃描） |
| `--fanout N` | 16 | 不一致的段再切成幾段 |
| `--fetch-rows N` | 20000 | 段小於這個筆數就直接撈明細 |
| `--max-fetch-rows N` | 2,000,000 | 差異多到超過這個筆數時，不再撈明細，只報各段的筆數（例如 Doris 整張表是空的） |
| `--recheck-delay SEC` | 60 | 重查前等幾秒；0 = 不重查 |
| `--float-scale N` | 6 | FLOAT/DOUBLE 在雜湊時四捨五入到小數 N 位。來源是 `NUMBER(p,s)`（p ≤ 15）時自動改用 s 位，所有小數位都會比到 |
| `--float-tol X` | 1e-12 | FLOAT/DOUBLE 逐筆比對時的相對誤差容許值 |
| `--explain` | | 印出兩邊的 SQL 後結束 |

## 結果表（`--result-db`）

`--create-result-tables` 會建立以下兩張表（加 `--result-replication 1` 給單台 BE 的測試環境用）：

- **`dq_run`**：每次執行一筆。內容是狀態 OK/DIFF/ERROR、兩邊筆數、段數、各類差異筆數、重查後消失的筆數、耗時和參數。執行失敗也會寫一筆 ERROR。
- **`dq_diff`**：差異明細，最多 `--max-diff-detail` 筆（預設 1000）。
  - `pk` 欄是 JSON，例如 `{"ID":"300"}`。
  - `VALUE_DIFF` 每個不同的欄位各一列，附兩邊的值。

時間欄位都是 UTC。

## 驗證

- **bench_wide（100 萬筆）**：沒有差異時，3907 段全部一致，耗時 2.2 秒。在 Doris 副本裡故意製造了以下差異，全部抓到，主鍵和欄位也都正確：
  - 刪掉幾筆（`MISSING_IN_DORIS`）
  - 多一筆（`EXTRA_IN_DORIS`）
  - 重複一筆（`DUPLICATE_IN_DORIS`）
  - 改 DECIMAL 小數第 4 位、把英文改成中文、改 1 微秒（`VALUE_DIFF`）

  整數主鍵分段和複合主鍵的雜湊分段都測過；也測過 4 層下鑽和重查（執行中途補上的列會被排除）。
- **ora2doris 的 test_case.json（255 種型別、編碼和邊界值）**：`scripts/tc_suite.py` 對每張表執行 oradq，**253/255 符合預期**。
  - 能載入的案例都回報一致，被拒絕的案例都回報缺少。
  - 另外 2 個是環境限制：TEXT-040 在這個環境建不了表；OTHER-003 用自訂的 select list。

## 各種主鍵型別的實測（`examples/pk_suite.rs`）

這個測試在本機的 Oracle 和 Doris 實際建表。每種主鍵型別的流程如下：

1. 建表、塞 2 萬筆，用 ora2doris 載入 Doris。
2. 完整比對和抽樣比對都要回報一致，而且每一段的指紋都要相同。這證明兩邊算出的規範化文字一致。
3. 在 Doris 動手腳：刪 2 筆、多 1 筆、重複 1 筆、改 1 筆的值。
4. 完整比對和「抽樣數大於筆數」的抽樣，都要剛好找到 (2, 1, 1, 1)。
5. 只抽 300 筆的小抽樣，不能回報任何不是故意製造的差異。

| 主鍵 | 結果 |
|---|---|
| NUMBER(10)（含負數、0） | PASS |
| NUMBER(38)（超過 64 位整數） | PASS |
| NUMBER(12,3) | PASS |
| VARCHAR2（中文、`'`、`\`、前後空白、emoji） | PASS |
| CHAR(12)（補空白） | PASS |
| NVARCHAR2 | PASS |
| DATE（含時間） | PASS |
| TIMESTAMP(6) | PASS |
| TIMESTAMP WITH LOCAL TIME ZONE | PASS |
| VARCHAR2 + NUMBER（複合） | PASS |
| NUMBER + DATE + VARCHAR2（三欄複合） | PASS |

TIMESTAMP WITH TIME ZONE 不能當 Oracle 主鍵（ORA-02329），所以沒有這個案例。

### 一千萬筆、五千萬筆（`--rows N`）

**條件：** 每邊抽 10 萬個主鍵（合計約 19 萬個），`--workers 4`。11 種主鍵在兩種規模下**全部通過**。

**每一個案例都自動檢查以下幾點：**
- **Oracle 抽主鍵：** 執行計畫是 `INDEX SAMPLE FAST FULL SCAN`，只讀主鍵索引裡被抽到的區塊，不碰資料表。
- **Oracle 查主鍵：** 執行計畫是 `INLIST ITERATOR` + `INDEX UNIQUE SCAN`。
- **shared pool：** 用 `V$SQL` 確認所有查主鍵的語句只用 **1 個 cursor**（約 400 次執行）。原因是用了 bind 變數，而且每批固定 500 個主鍵。
- **Doris 查主鍵：** 從 profile 確認 short key 索引有用上（`RowsKeyRangeFiltered` > 0）。
- **兩個方向的主鍵轉換：** Oracle 抽到的主鍵在 Doris 都查得到，Doris 抽到的在 Oracle 也都查得到。
- **抽樣不誤報：** 不會回報任何不是故意製造的差異。

| 主鍵 | 一千萬：抽樣 | 一千萬：完整比對 | 五千萬：抽樣 | 五千萬：完整比對 |
|---|---|---|---|---|
| NUMBER(10) | 4.6 s | 3.4 s | 19.9 s | 20.3 s |
| NUMBER(38) | 4.8 s | 4.0 s | 16.5 s | 24.3 s |
| NUMBER(12,3) | 5.0 s | 4.7 s | 16.3 s | 26.4 s |
| VARCHAR2 | 4.3 s | 3.8 s | 16.2 s | 24.3 s |
| CHAR(12) | 4.1 s | 4.0 s | 13.6 s | 23.9 s |
| NVARCHAR2 | 3.8 s | 4.1 s | 14.8 s | 23.8 s |
| DATE | 4.6 s | 4.9 s | 8.3 s | 27.4 s |
| TIMESTAMP(6) | 4.3 s | 4.8 s | 8.5 s | 27.0 s |
| TIMESTAMP WITH LOCAL TZ | 5.0 s | 5.6 s | 9.3 s | 28.4 s |
| VARCHAR2 + NUMBER | 4.0 s | 4.6 s | 6.2 s | 24.9 s |
| NUMBER + DATE + VARCHAR2 | 5.7 s | 5.6 s | 15.5 s | 30.5 s |

**怎麼看這張表：**
- 測試表只有 4 個欄位，完整比對本來就很快。即使這樣，到五千萬筆時抽樣也已經比完整比對快。表越寬、筆數越多，差距越大。
- 抽樣的時間主要花在「到兩邊查主鍵」。五千萬筆比一千萬筆慢，最可能的原因是本機 Oracle Free 的 buffer cache 只有 688 MB，裝不下五千萬筆的表和索引，隨機查詢常常要讀磁碟。公司的 Oracle 通常有更大的 SGA，這一段應該會比較快，但本機沒辦法驗證。

**這組測試抓到並修正的三個「沒走索引」問題：**

| 位置 | 原本的寫法 | 結果 | 改成 |
|---|---|---|---|
| Oracle，文字主鍵 | 常數用 `UTL_RAW.CAST_TO_VARCHAR2(..)` 組（PL/SQL 函式，不算常數） | 500 個值時變成全表掃描 | `TO_CHAR(UNISTR(..))`，現在改用 bind |
| Oracle，TIMESTAMP WITH LOCAL TIME ZONE 主鍵 | 用 `TO_TIMESTAMP_TZ(..)` 轉換 bind 值 | 型別不同，Oracle 改去轉換欄位 | 再 `CAST(.. AS TIMESTAMP WITH LOCAL TIME ZONE)` |
| Doris，DECIMAL 主鍵 | 常數的精度和欄位不同 | Doris 改去轉換欄位，short key 索引失效 | 常數先 `CAST` 成欄位的型別 |

三個問題的共同原則是：**轉換常數，不轉換欄位。**

```bash
# 大規模：4 個 session、案例之間休息、每步限時、磁碟不夠就停
./dev.sh "STEP_TIMEOUT=300 MIN_FREE_GB=4 cargo run --release --example pk_suite -- --rows 50000000 --drop --workers 4 --pause 60"
```

**保護電腦的機制：**
- 測試程式每一步都有看門狗。超過 `STEP_TIMEOUT`，就停掉那一步和它在 Oracle 上的 session，避免沒走索引的查詢把電腦卡住。
- 每個案例開始前檢查 VM 磁碟，剩不到 `MIN_FREE_GB` 就停。
- 五千萬筆的表在 Oracle 和 Doris 各佔數 GB。Doris 刪表後要幾分鐘才回收空間，磁碟緊的話案例之間要多休息。

```bash
./dev.sh "cargo run --release --example pk_suite"          # 全部
./dev.sh "cargo run --release --example pk_suite varchar"  # 只跑一種
```

測試表留在 Oracle 的 `DQPK_*` 和 Doris 的 `dqpk.pk_*`，每次執行會重建。

### 沒有 dba_extents、不能平行（`--workers 1`）

模擬最嚴格的權限：Oracle 只用 1 個 session、不切 ROWID、不加 PARALLEL。一千萬筆，非整數主鍵（hash 分段），故意做 5 個差異：

| 主鍵 | 兩邊一致 | 有 5 個差異 | 主鍵掃描 |
|---|---|---|---|
| VARCHAR2(60 CHAR) | 13.7 s，Oracle 全表掃描 1 次 | 19.5 s，2 次 | 5 段、12,292 筆（主鍵 + 指紋） |
| VARCHAR2 + NUMBER | 15.4 s，1 次 | 20.6 s，2 次 | 5 段、12,170 筆 |
| NUMBER + DATE + VARCHAR2 | 17.7 s，1 次 | 25.8 s，2 次 | 5 段、12,318 筆 |

從 `V$SQL_PLAN` 看到的執行計劃（20 萬筆的兩欄主鍵表）：

| 步驟 | Oracle 執行計劃 |
|---|---|
| 第 0 層 | `TABLE ACCESS FULL` + `HASH GROUP BY` |
| 主鍵掃描 | `TABLE ACCESS FULL` |
| 撈明細、重查 | `INLIST ITERATOR` + `INDEX UNIQUE SCAN`（同一個 cursor） |

另外用 `ORADQ_ARGS="--pk ID,C --force-key-scan" python3 oradq/scripts/tc_suite.py` 把 255 種型別、編碼的值放進主鍵，強制每筆都走主鍵掃描和依主鍵回查。能當主鍵的型別全部判定正確，包括上面「回不去」的主鍵。

## 已知限制

- **規範化文字兩邊算得不一樣**的情況。結果仍然正確，但那幾段每次都要逐筆比，比較慢：
  - **造字（`--eudc-map`）**：Oracle 把造字轉成 PUA，ora2doris 依對照表轉成正式字。含造字的列，雜湊一定不一致。
  - **NUMBER 存進 VARCHAR、而且值極端**（例如 1E-130）：Oracle 會輸出科學記號。
  - **來源是 BINARY_FLOAT/BINARY_DOUBLE、存成 Doris FLOAT/DOUBLE**：Oracle 依 double 的精確二進位值四捨五入，Doris 不是（2.675 取 2 位：Oracle 得 2.67，Doris 得 2.68）。只有小數位數剛好是 `--float-scale`+1、最後一位是 5 的值會對不上。來源是 `NUMBER(p,s)`（p ≤ 15）時，改成四捨五入到 s 位，兩邊完全一致，不受這個問題影響。
- **CLOB/NCLOB**：雜湊階段只涵蓋「長度 + 前 950 個字」，其餘部分只在撈明細時比對。若兩邊長度相同、只有後段不同，就抓不到。
- **不比對的型別**：RAW/BLOB/LONG/INTERVAL/JSON 等。執行時會列在 `columns_skipped`，可用 `--exclude-columns` 排除。
- **NVARCHAR2 在非 Unicode 的資料庫裡**：Oracle 端會先轉成資料庫字元集，不在其中的字會變成 `?`，那些列改由逐筆比對處理。
- **主鍵的值本身「回不去」**：西元前的日期、壞掉的多位元組文字、Oracle 和 ora2doris 轉法不同的字（造字）。這種主鍵用常數回查時，Oracle 找不到原本那筆：
  - 完整比對：撈明細時發現有主鍵沒撈到，就改成依段撈明細（多一次全表掃描），報表的 `key scan` 那行會註明。結果正確。
  - 抽樣：這種主鍵算進 `unusable keys`（未驗證），不會算成一致。
- **非整數主鍵的文字超過約 4000 bytes**：算分段用的主鍵 MD5 會出現 ORA-01489。
- **只在本機的 Oracle 23ai 和 Doris 4.1.5 上實測過**：
  - Oracle 11g（`DBMS_OBFUSCATION_TOOLKIT`）的路徑還沒有實機驗證；
  - 公司的 Doris 若是 2.x，`char()`、`regexp_replace` 等函式要再確認。

## 開發

```bash
./dev.sh "cargo build --release && cargo test --release"   # 在 ora2doris-dev 容器內編譯
python3 scripts/tc_suite.py                                 # 跑 test_case.json 全部案例
./build-linux.sh amd64                                      # 產生 pod 用的 binary
```

程式結構：

| 檔案 | 內容 |
|---|---|
| `src/cli.rs` | 參數 |
| `src/schema.rs` | 兩邊的欄位配對、決定每欄的比較方式 |
| `src/sqlgen.rs` | 兩邊的規範化 SQL 和分段查詢 |
| `src/compare.rs` | 分段搜尋、撈明細、逐筆比對、重查 |
| `src/normalize.rs` | 逐筆比對時的值正規化 |
| `src/db.rs` | Oracle（透過 ora2doris 的 OCI）和 Doris（MySQL 協定） |
| `src/report.rs` | 文字摘要和結果表 |
