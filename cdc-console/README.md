# Doris Loader（cdc-console）

CDC runner 要同步哪些表、怎麼同步，存在 Doris 的 `cdc_meta.sync_table`。Doris Loader 是管理這張表的網頁：帳號密碼登入、角色權限、左側導航、中英雙語。程式目錄和執行檔名稱是 `cdc-console`。

```
runner ──讀──▶ cdc_meta.sync_table ◀──增刪改── Doris Loader（網頁）
```

## 1. Doris 表（`sql/schema.sql`）

| 欄位 | 型別 | 說明 |
|---|---|---|
| `name` | VARCHAR | 來源表，例如 `ERP.ORDERS`（主鍵） |
| `enabled` | BOOLEAN | runner 只讀 `true` 的列 |
| `cfg` | VARIANT | 這張表的同步選項，由網頁表單產生，例如 `{"ignore_delete":true}`（見下方「同步選項」） |
| `_doris_updated_at` | DATETIME(6) | Doris 在每次 INSERT / UPDATE 自動填入；網頁也拿它當版本號，防止兩個人同時修改 |

runner 每次執行開頭讀取：

```sql
SELECT name, cfg FROM cdc_meta.sync_table WHERE enabled ORDER BY name;
```

`cfg` 讀出來是 JSON 字串。runner 每次執行開頭讀一次，所以網頁上的修改下一輪生效。

### 表單上的選項（存在 cfg）

使用者在新增、編輯頁填表單，不需要寫 JSON。每個欄位旁的 ⓘ 滑過會顯示說明。

| cfg 的鍵 | 畫面名稱 | 型別 | 意思 |
|---|---|---|---|
| `model` | （不顯示在畫面） | 固定 `"unique"` | 目前只支援 Doris UNIQUE KEY 表，每次存檔自動寫入 |
| `uk_cols` | UK 欄位（必填） | 字串陣列，例如 `["ORDER_ID","LINE_NO"]` | Doris UNIQUE KEY 的欄位，依序。可按「查詢 Oracle」用 PK / UK 帶入 |
| `retention_days` | 保留天數（必填） | 整數 1–365（最多一年） | Doris 表資料保留天數 |
| `ignore_delete` | 忽略刪除 | 布林 | 開啟時，trigger 記錄的 D 不套用到 Doris |

- **runner 讀取（Doris）：** VARIANT 會把 `true`/`false` 存成 `1`/`0`，要把 `true`、`1`、`"true"` 都當成開；沒有的鍵用預設值。例如 Python：`str(cfg.get("ignore_delete", False)).lower() in ("1", "true")`。PostgreSQL 版是 JSONB，布林保持 `true`/`false`。
- **存檔只改表單上的選項：** `cfg` 裡其他既有的鍵會原封不動保留。
- **加新選項：** 在 `src/options.rs` 的 `OPTIONS` 加一筆（鍵、種類 Bool / Columns / Days、所屬區塊、中英文名稱、說明、預設值）。表單、列表欄位（含排序與篩選）、存檔、驗證都會自動跟上。

另外一張 `cdc_meta.audit_log` 是稽核紀錄，只有 Doris Loader 會寫入，見第 7 節。

## 2. 後端資料庫：Doris 或 PostgreSQL

| | Doris（預設） | PostgreSQL |
|---|---|---|
| 版本 | — | PostgreSQL 18（實測 18.7） |
| 建表 | `sql/schema.sql` | `sql/schema_pg.sql` |
| 啟動參數 | `--backend doris --doris-host ...`，密碼 `DORIS_PASSWORD` | `--backend pg --pg host:port --pg-db ... --pg-user ...`，密碼 `PG_PASSWORD` |
| 編譯 | `cargo build --release` | `cargo build --release --features pg` |
| cfg 型別 | VARIANT（布林讀回 1/0） | JSONB（布林保持 true/false） |
| 稽核保留 | 動態分區，自動保留 24 個月 | 由排程刪除 24 個月前的資料（`purge-audit` 指令，Helm 用 CronJob 每天跑） |
| 稽核防竄改 | Doris 沒有只能 INSERT 的權限 | `doris_loader` 只有 SELECT、INSERT，改不了也刪不了稽核紀錄 |

- 兩邊的程式碼、畫面、行為都相同：頁面只透過 `src/store/mod.rs` 的 `Store` trait 存取資料，實作分別在 `store/doris.rs` 和 `store/pg.rs`。
- PostgreSQL 版的所有值都用 bind 參數傳入；時間用 `timestamptz`，`updated_at` 由 trigger 更新。
- 不需要 PostgreSQL 的話，不加 `--features pg`，就不必下載 postgres 套件。

## 3. 查詢 Oracle 表資訊（選用）

新增、編輯頁的來源表旁有「查詢 Oracle」按鈕，跳出視窗顯示該表的 PK / UK、分區（方式、分區欄位、分區數）、索引、欄位與型別。PK / UK 那一列有「帶入為 UK 欄位」。

- 編譯：`cargo build --release --features oracle`（可以和 `pg` 一起：`--features oracle,pg`）。使用 ora2doris 的 OCI，執行時需要 Oracle Instant Client（`LD_LIBRARY_PATH`）。
- 啟動：`--oracle-dsn host:port/service --oracle-user USER`，密碼放 `ORACLE_PASSWORD`。沒給 `--oracle-dsn` 時按鈕顯示為灰色，滑鼠移上去會說明未設定 Oracle 連線。
- 查的是 `ALL_*` 資料字典，帳號要看得到那些表：對表有 SELECT，或 `SELECT_CATALOG_ROLE` / `SELECT ANY DICTIONARY`。

## 4. 執行

```bash
cargo build --release
# 建帳號：格式見 users.example.txt，每行 user:role:hash，role = viewer | editor | approver | admin
cp users.example.txt users.txt && chmod 600 users.txt
./target/release/cdc-console hash-password            # 輸入密碼（至少 12 字），印出 hash
echo 'stan:admin:<貼上 hash>' >> users.txt

DORIS_PASSWORD=... ./target/release/cdc-console \
  --listen 127.0.0.1:8080 --doris-host doris-fe --doris-user doris_loader \
  --users users.txt --env-label 正式環境 --default-time-zone Asia/Taipei
```

`--help` 會列出所有參數。注意：
- 帳號檔每次登入都會重新讀，所以加人、改角色不用重啟。已經登入的人，要等 session 到期後才會套用新角色。
- 時間一律以 UTC 存在 Doris：程式連線時固定 `SET time_zone = '+00:00'`，不受 Doris 伺服器時區設定影響。畫面依使用者選的時區顯示（左下角切換，記在 `tz` cookie），用 Doris 的 `CONVERT_TZ` 轉換，日光節約時間也正確。`--default-time-zone` 是使用者還沒選之前的預設，例如 `Asia/Taipei`；不指定就是 UTC。稽核紀錄的起迄日期也以使用者選的時區計算。
- `--env-label` 會顯示在每頁頂端。內容含「正式」或 prod 時顯示紅色，其他顯示黃色，用來避免把測試環境和正式環境搞混。
- 執行檔已經包含模板、Bootstrap、css 和 js，部署只要放這一個檔案，加上帳號檔。

## 5. 角色

| 角色 | 看列表、設定、變更歷史 | 新增、修改、啟用和停用、還原、匯入 | 核准別人的變更申請 | 刪除、稽核紀錄 |
|---|---|---|---|---|
| viewer | ✓（含匯出 JSON） | | | |
| editor | ✓ | ✓ | | |
| approver | ✓ | ✓ | ✓ | |
| admin | ✓ | ✓ | ✓ | ✓ |

admin 另外可以看「稽核紀錄」頁。

- 權限由伺服器檢查，不是只把按鈕藏起來。viewer 直接送 POST 也會收到 403。
- 程式裡的權限檢查只看角色，例如 `me.require(Role::Editor)`，不會檢查帳號名稱。

## 6. 介面與語言

- 說明文字少、按鈕明顯：能做的事都是看得到的按鈕，差異、格式範例這類細節點了才展開。左側導航有同步表管理、變更申請（editor 以上）、稽核紀錄（admin）、帳號資訊；表名、編號這類文字不能點，要做的事一律是按鈕；左下角有登出、語言和時區切換。手機寬度時收進左上角選單。
- 不會換頁的動作都在彈出框裡完成：編輯、新增、變更歷史、匯入、審核或檢視申請，都在目前頁面上開一個框，框裡可以再點（例如編輯 → 變更歷史），左上「← 返回」回上一步，關掉框就回到原來的頁面（有送出變更的話會重新整理）。確認問題（停用、刪除、還原、核准）也是自己做的框，不用瀏覽器原生的跳窗。直接打開網址（例如書籤）時，這些頁面仍然是完整的一頁。
- 每頁左上角（環境標籤旁）有「導覽」按鈕：按了以後一步一步框出這頁的按鈕和區塊，說明它做什麼（上一步 / 下一步、方向鍵、Esc 關閉）。看不到的按鈕（沒有權限、手機寬度）會自動跳過。
- 同步表列表右上有「匯出 JSON」「匯入 JSON」「新增同步表」；每列最右邊有「編輯」（viewer 看到「檢視」）、「停用 / 啟用」（送出申請）、「變更歷史」。編輯頁左下有紅框的「刪除」按鈕。
- 頁面沒有另外的大標題：你在哪一頁看左側高亮。單筆設定、變更歷史、申請、匯入頁上方有麵包屑可以回上一層。變更歷史和稽核紀錄的差異預設收合，點「差異」展開。變更歷史每一列最右邊有還原按鈕。
- 每張資料表格（同步表列表、稽核紀錄）都能排序和篩選：點欄位標題排序，再點一次反向；標題旁的漏斗圖示打開該欄的篩選（狀態和是/否選項是單選、文字欄位是「包含」、時間是起迄日期，依使用者時區），有篩選的欄位漏斗變金色，表格上方列出目前條件，按 × 拿掉單一條件。排序和篩選都放在網址上，可以分享或加入書籤；稽核紀錄的分頁會保留它們。
- 稽核紀錄有分頁：顯示「第 51–100 筆，共 N 筆」、頁碼列（第一頁、前後兩頁、最後一頁）、每頁 25 / 50 / 100 / 200 筆、跳至第幾頁；換頁保留篩選與排序，超過最後一頁會顯示最後一頁。
- 稽核紀錄的「差異」用 git diff 的樣式顯示修改前後：紅色 `-` 是刪掉的行、綠色 `+` 是新增的行，左邊是新舊行號。比對前會先排序鍵、把 VARIANT 的 1/0 還原成 true/false，避免只是格式不同也被當成變更。
- 匯出 / 匯入 JSON：見下方「匯入與匯出」。
- 語言：繁體中文（預設）和英文。第一次進來看瀏覽器的語言偏好（第一順位是英文就用英文），切換後記在 `lang` cookie。
- 所有文字在 `src/i18n.rs`：`Texts` struct 的每個欄位是一段文字，`ZH` 和 `EN` 各一份，漏翻任何一段都會編譯失敗。要加第三種語言，就再加一份 `Texts`，並在 `Lang` 加一個值。
- 樣式在 `static/app.css`，開頭的顏色變數可以換成公司的標準色。

### 匯入與匯出

同步表列表右上有「匯出 JSON」（所有角色）和「匯入 JSON」（editor 以上）。匯出的檔案可以直接匯入回去，用來搬環境、備份，或從舊的 YAML 轉過來（舊 YAML 先用一次性腳本轉成這個格式）。

```json
{"format": "doris-loader/v1",
 "tables": [{"name": "ERP.ORDERS", "enabled": true,
             "cfg": {"uk_cols": ["ORDER_ID"], "retention_days": 30, "ignore_delete": false}}]}
```

- **用 JSON，不用 YAML 或 CSV**：值的型別明確，跟 cfg 欄位的存法一樣。YAML 會把 `no` 變成 false、`1.10` 變成 1.1，縮排錯一格意思就變；CSV 有 Excel 的 BOM 和編碼問題，也分不出數字和字串。
- **嚴格檢查**：不認得的鍵（例如打錯成 `uk_col`）、型別不對（`"30"` 加了引號、用 1 代替 true）都算錯誤，不會猜。必填、欄位名稱、1–365 天的檢查跟表單相同。
- **只要有一個錯誤，整份都不套用**，頁面會列出每一筆的問題（第幾筆、哪張表、哪個欄位）。
- **先預覽再送出**：預覽列出新增、修改（git diff 樣式）和不變的表，按「確認匯入」送出一筆變更申請，核准後才寫入。「不變」比的是值的意思：沒有 `ignore_delete` 等於 false，VARIANT 的 1 等於 true。
- **檔案裡沒有的表不會被刪除或停用**。已存在的表只換掉表單管的選項，cfg 裡其他的鍵保留。
- **防止覆蓋別人的修改**：預覽帶著整張表的版本指紋，送出時在寫入鎖內重算；預覽之後有人改過任何一張表，就不送出，改為重新顯示最新的比對。核准時每張表的版本會再檢查一次。
- **稽核**：核准套用後，每張表各記一筆 `create` 或 `update`（記在申請人名下，含修改前後，之後可以據此還原）。
- 匯出只寫表單管的選項，不寫 `model` 和其他鍵；舊資料如果缺必填值，匯出時會省略該值，匯入時會被指出來。
- 核准後寫入是一張一張做的，中途資料庫出錯時，前面已寫入的表會保留，申請標成「套用失敗」並說明寫到哪一張、哪一張失敗。

### 變更歷史與還原

同步表列表每列、每張表的編輯頁右上、稽核紀錄每列都有「變更歷史」按鈕（已刪除的表也看得到），列出這張表的每次新增、修改、啟用和停用、刪除、還原。每一列最右邊可以把表「還原成修改前」或「還原成這一版」（點「差異」可以先看那次改了什麼）。

- 還原不用另外的表：稽核紀錄每次變更都存了修改前後的完整設定。用「表名 + 動作 + 微秒時間」找回那一筆，Doris 的稽核表沒有 id 也能用。
- 版本一律由伺服器從稽核表重新讀，不信任瀏覽器送來的內容；也要通過現行的檢查（例如舊版本沒有保留天數，就不能直接還原，要改用編輯頁）。
- 還原本身記一筆 `restore` 稽核（含修改前後），所以還原也能再還原。
- 限制：只能還原稽核保留期內（24 個月）的紀錄；寫進備援檔（資料庫當時寫不進去）的事件不在稽核表裡，不能還原。

### 覆核（一律開啟）

所有變更都走「四眼原則」，沒有開關：新增、修改、啟用和停用、刪除、還原、匯入都不會直接生效，而是變成一筆「變更申請」（左側選單「變更申請」），要由另一位 approver 或 admin 核准才套用。

- 不能核准自己的申請，不論角色；所以至少要有兩個人有核准權限（只有一個 admin 時，他自己的變更沒人能核准）。申請人可以撤回，核准者可以退回並寫備註。
- 申請存的是「要改成什麼」加上「根據哪個版本改的」。核准時先檢查每張表在申請之後有沒有被改過（或被新增、刪除），有任何一張變了就整個不套用，申請標成「套用失敗」並說明原因，要重新送出。
- 「待核准 → 已核准」是一個有條件的 UPDATE（`WHERE status = 'pending'`），兩個人同時按核准也只會套用一次。
- 稽核：送出記 `request`；每張表的變更記在申請人名下（`create` / `update` / …，含修改前後）；核准者另記一筆 `approve`（或 `reject` / `withdraw`）。
- 需要 `change_request` 表（`sql/schema.sql`、`sql/schema_pg.sql`）。誰是 approver 由帳號檔或 Keycloak 群組決定。

### 多副本（`--shared-sessions`，只限 PostgreSQL）

預設 session 和登入失敗次數都在記憶體裡，只能跑一個副本。後端是 PostgreSQL 時加 `--shared-sessions`：

- session 存在 `web_session` 表，只存 token 的 SHA-256，拿到這張表也偷不到可用的 cookie。登入失敗次數存在 `login_failure` 表，所以鎖定在每個副本都有效。
- 寫入用 PostgreSQL 的 advisory lock 排隊，所以不同副本不會同時改同一份清單；核准只會成功一次。
- 重啟或滾動升級時使用者不用重新登入。
- Doris 不支援這個模式：它是分析型資料庫，沒有資料列鎖，也沒有原子的「比對後才寫入」，Doris 版維持一個副本。

### SSO（Keycloak）

加 `--oidc-issuer` 後登入頁多一個「使用公司帳號登入（SSO）」：

```bash
OIDC_CLIENT_SECRET=... cdc-console ... \
  --oidc-issuer https://sso.example.internal/realms/company --oidc-client-id doris-loader \
  --oidc-redirect https://doris-loader.example.internal/login/callback
```

- 流程是標準的 authorization code + PKCE（S256）。state、nonce 和 PKCE verifier 放在一個 10 分鐘的 HttpOnly cookie，所以多副本時任何一個 pod 都能完成登入。
- ID token 檢查 `iss`、`aud` / `azp`、`exp`、`nonce`。token 是本程式透過 TLS 直接向 token endpoint 取得的，依 OpenID Connect Core 3.1.3.7 不另外驗簽章，所以正式環境的 issuer 一定要是 https。
- 角色來自 ID token 的 `roles`（`--oidc-roles-claim` 可改成 `resource_access.doris-loader.roles` 這種路徑），取最高的那個；沒有任何 Doris Loader 角色就拒絕登入並記一筆 `login_failed`。使用者名稱是 `preferred_username`。
- 誰有什麼權限在 Keycloak 管：client roles viewer / editor / approver / admin 指派給群組，把人加進群組就好，平台不需要帳號管理頁。
- SSO 使用者登出時也會導到 Keycloak 的登出頁，否則下次按 SSO 會直接登入。
- 本機帳號（users.txt）照常可用，至少保留一個 admin，在 Keycloak 故障時使用。
- 本機試用：`dev/keycloak/` 有 docker-compose 和 realm 設定（client、群組、角色對應、測試帳號 alice / bob / carol / dave / erin，密碼 `pass-<名字>-123456`）。

## 7. 安全措施

| 項目 | 做法 |
|---|---|
| 密碼 | argon2 雜湊。帳號不存在時也會跑一次雜湊，帳號錯和密碼錯的回應和花費時間都一樣 |
| 暴力猜密碼 | 同一個帳號失敗 5 次，鎖這個帳號 15 分鐘；同一個 IP 失敗 30 次，鎖這個 IP 15 分鐘。IP 的門檻比較高，是因為很多人可能共用同一個 IP，不能讓一個人打錯密碼就鎖住所有人 |
| session | 32 bytes 隨機 token，存在伺服器記憶體，登出時立即失效。閒置 30 分鐘、或登入後 8 小時，自動登出。重啟程式所有人要重新登入 |
| cookie | `__Host-cdc_session`，設定 `HttpOnly; Secure; SameSite=Strict; Path=/` |
| CSRF（其他網站冒用身分送請求） | 除了 SameSite=Strict，所有 POST 的 `Origin` header 都必須和 `Host` 相同 |
| XSS（網頁被塞入惡意程式） | askama 預設跳脫 HTML；CSP 設定 `default-src 'self'`，頁面沒有 inline script |
| SQL injection | 名稱只接受 `OWNER.TABLE` 格式和英數字加 `_ $ #`；cfg 由程式依表單選項產生（serde_json 輸出）後才跳脫寫入 |
| 同時修改 | `UPDATE ... WHERE _doris_updated_at = <打開頁面時的值>`；回 0 列就提示「已經被別人修改」，不會蓋掉別人的修改 |
| 稽核 | 每次登入（成功、失敗、被鎖）、登出和每次修改，都寫進 Doris 的 `cdc_meta.audit_log`（每月一個分區，保留 24 個月），內容有時間（以 UTC 存，依使用者時區顯示）、帳號、IP、動作、修改前後的完整設定。寫成功才回應。Doris 暫時寫不進去時，改寫到本機的備援檔（`--audit-log`，預設 `audit-fallback.log`），使用者的操作不會因此被擋住。管理者可以在「稽核紀錄」頁依帳號、動作、設定名稱、日期查詢 |
| 其他 header | `X-Frame-Options: DENY`、`nosniff`、頁面設定 `Cache-Control: no-store` |

### 部署時要做的事

- **前面放 nginx 處理 HTTPS。** 沒有 HTTPS 時，Secure cookie 不會被送出，會登入不了。`--insecure-cookie` 只能在純 HTTP 的測試環境用。
- **nginx 要保留 Host header，並傳真實 IP：**
  ```nginx
  proxy_set_header Host $host;
  proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
  ```
  加上 `--trust-proxy`，程式才會用真實 IP 做登入鎖定和稽核。沒加的話，所有人的 IP 都是 nginx 的，所有人的失敗次數會加在一起算，累積 30 次就會把大家一起鎖住。
- **程式只監聽 127.0.0.1，** 讓外面只能經過 nginx 連進來。
- **Doris 用專用帳號，只給 cdc_meta 的權限：**
  ```sql
  GRANT SELECT_PRIV, LOAD_PRIV ON cdc_meta.* TO 'doris_loader'@'%';   -- 完整的帳號建立見 sql/schema.sql 最後一節
  ```
- **`users.txt` 權限設成 600，** 不要放進 git。

## 8. 登入方式

所有登入方式最後都只產生一個 `Identity { user, role, source }`，之後的 session 和權限檢查都一樣，不管是怎麼登入的：本機帳號（`src/auth/local.rs`）或 Keycloak（`src/auth/oidc.rs`，見上方「SSO」）。程式裡的權限檢查只看角色。

## 9. 測試

- `cargo test`：單元測試，涵蓋名稱檢查、跳脫、選項讀寫（含 VARIANT 的 1/0）、cookie 解析、語言切換的返回路徑（不會被導到外部網站）。
- `cargo test` 也會跑 `tests/ui_rules.rs`：把介面原則寫成檢查，掃描所有頁面模板和 `static/app.js`。違反就失敗，並指出檔案和行數：
  - 不用瀏覽器原生的跳窗。
  - 文字不能點，動作一律是按鈕。
  - 不換頁的按鈕要在彈出框開（`data-modal`）。
  - 不把動作藏進「⋯」選單。
  - 頁面上不放說明段落、提示橫幅或頁尾。
  - 每頁都有導覽，而且每一步都有說明。
- `scripts/e2e.sh`：對執行中的程式跑 126 項檢查（`BACKEND=pg` 改測 PostgreSQL），包括登入、鎖定、三種角色的權限、CSRF、XSS、SQL injection、同時修改、選項讀寫與驗證、排序與篩選、稽核紀錄、diff 與分頁、時區、header、語言切換、登出。這個腳本會清空 `cdc_meta.sync_table`，並讓 editor1 被鎖 15 分鐘。
- `scripts/e2e_approval.sh`：覆核流程 36 項：申請、權限、不能核准自己、版本過期不套用、退回、撤回、刪除 / 匯入 / 還原走申請。
- `scripts/e2e_shared.sh`：兩個副本共用 PostgreSQL（18080 和 18081，加 `--shared-sessions`）：session 和鎖定跨副本、token 只存雜湊、兩邊同時核准只套用一次、重啟後 session 還在。
- `scripts/e2e_sso.sh`：SSO 21 項，對 `dev/keycloak` 的 Keycloak 跑真的登入表單：PKCE、角色對應、沒有角色被拒、偽造 state / 重送 code 被拒、SSO 帳號走覆核、登出導到 Keycloak。
- `scripts/e2e_ui.js`：用真的 Chrome 照人的操作點一遍（會新增一張 `UI.T<亂數>` 的表）。檢查新增、編輯、變更歷史、審核都在彈出框裡完成、不換頁；停用、還原、核准問的是自己做的框，取消就不送出；框裡可以返回、可以跑導覽。瀏覽器原生的跳窗只要出現一次就失敗。
- `scripts/ui_check.js`：用 Playwright 開真的 Chrome 檢查：三種角色登入時間、每一頁切換中英文後停在原頁、存檔失敗後切換語言、css 網址帶版本號、console 沒有錯誤。用法寫在檔案開頭。

## 10. 部署到 Kubernetes

### Image（`Dockerfile`）

在 repo 根目錄建（Oracle 查詢用到 `../ora2doris`）：

```bash
docker build -f cdc-console/Dockerfile -t <registry>/doris-loader:0.1.0 .                # 含 Oracle Instant Client
docker build -f cdc-console/Dockerfile --target slim -t <registry>/doris-loader:0.1.0-slim .  # 不含
```

- 一個執行檔同時支援 Doris、PostgreSQL 和 Oracle 查詢；兩種 image 只差有沒有 Instant Client。
- 內網不下載 Instant Client：把對應架構的 zip（例如 `instantclient-basic-linux.x64-19.19.0.0.0dbru.zip`）放在 `cdc-console/docker/`，不會 commit。
- 以 uid 10001 執行，不需要 root；收到 SIGTERM 會處理完進行中的請求再結束。
- 需要 BuildKit（Docker 23 以後預設，或裝 buildx）：`Dockerfile.dockerignore` 和快取掛載都要靠它。

### Helm chart（`deploy/helm/doris-loader`）

```bash
kubectl create secret generic doris-loader-cred --from-literal=DORIS_PASSWORD=... [--from-literal=ORACLE_PASSWORD=...]
kubectl create secret generic doris-loader-users --from-file=users.txt
helm upgrade --install doris-loader deploy/helm/doris-loader \
  --set credentials.existingSecret=doris-loader-cred --set users.existingSecret=doris-loader-users \
  --set doris.host=doris-fe.doris.svc --set ingress.host=doris-loader.example.internal \
  --set app.envLabel=正式環境
```

| 設計 | 原因 |
|---|---|
| 預設 1 個 replica、`Recreate` | session 和登入鎖定在記憶體裡，多個 pod 彼此不認得；升級或重啟時大家要重新登入 |
| `backend: pg` + `sharedSessions: true` 才能 `replicaCount` > 1 | session 放 PostgreSQL，改成 RollingUpdate（maxUnavailable 0）加 PodDisruptionBudget；chart 會擋掉 Doris 多副本和共用 RWO 備援磁碟的設定 |
| `oidc.*` | Keycloak 登入；redirect 預設 `https://<ingress.host>/login/callback`，client secret 放 `OIDC_CLIENT_SECRET`；CSP 的 form-action 會自動允許 issuer（登出要導過去） |
| PG 稽核保留：CronJob 每天跑 `purge-audit` | 用另一個只能讀、刪稽核表的帳號（`doris_loader_retention`，密碼 `PG_RETENTION_PASSWORD`），網頁帳號仍然只能新增稽核；Doris 靠動態分區自己清，不產生 CronJob |
| 一定走 HTTPS（Ingress + TLS） | session cookie 是 `__Host-` + Secure，瀏覽器只在 HTTPS 送 |
| `--trust-proxy` 預設開 | 稽核的 IP 和每 IP 登入限制要用 Ingress 加的 X-Forwarded-For；開 `networkPolicy` 讓 pod 只能從 Ingress 連進來，才不會被偽造 |
| 帳號檔用 Secret 以目錄掛載 | 程式每次登入都重讀，kubelet 約一分鐘內更新：加減帳號不用重啟（subPath 不會更新，所以不用） |
| 密碼放 Secret（建議 `existingSecret`） | 不寫進 Helm release；chart 自己建的 Secret 改了會帶 checksum 觸發重啟 |
| 稽核備援檔可選 PVC | 資料庫寫不進去時事件存在這裡；用 emptyDir 的話 pod 換掉就沒了 |
| 根目錄唯讀、drop 所有 capability、不掛 ServiceAccount token | 程式只需要寫 `/var/lib/doris-loader` 和 `/tmp`（Oracle client 的診斷檔），不呼叫 Kubernetes API |
| startup / readiness / liveness 都打 `/healthz` | 啟動時連不上資料庫或 Oracle 會直接結束並在 log 寫原因，`kubectl logs` 就看得到 |

沒有 pg_cron 也沒關係：`purge-audit` 也可以用一般 cron 跑（`cdc-console purge-audit --backend pg --pg HOST:PORT --pg-user doris_loader_retention --keep-months 24`，密碼放 `PG_PASSWORD`）。

## 11. 檔案

```
cdc-console/
  Cargo.toml
  sql/schema.sql         Doris 建表
  sql/schema_pg.sql      PostgreSQL 建表
  src/main.rs            參數、啟動、hash-password 指令
  src/web.rs             路由、登入檢查、角色檢查、安全 header、CSRF
  src/store/mod.rs       Store trait 與共用型別
  src/store/doris.rs     Doris 實作
  src/store/pg.rs        PostgreSQL 實作（feature pg）
  src/meta.rs            Oracle 表資訊的資料結構
  src/oracle.rs          查 Oracle 資料字典（feature oracle）
  src/audit.rs           稽核備援檔（Doris 寫不進去時）
  src/i18n.rs            中英文字、語言與時區判斷
  src/options.rs         表單上的同步選項（加選項改這裡）
  src/diff.rs            稽核紀錄的 git 風格逐行差異
  src/transfer.rs        JSON 匯出、匯入的格式與檢查、預覽比對
  src/change.rs          變更申請裡的一筆變更（含版本），覆核用
  src/auth/mod.rs        Role、Identity、Session、登入失敗鎖定
  src/auth/local.rs      帳號檔、argon2
  src/auth/oidc.rs       Keycloak（OIDC，授權碼 + PKCE）
  templates/             base（頂欄＋左側導航）/ login / list / edit / account / audit / import / history / requests / request / oracle_meta / _table（表頭排序篩選）/ error
  static/                Bootstrap 5.3.8、app.css（企業風格樣式）、app.js、favicon.svg
  scripts/e2e.sh         端對端測試（curl）
  scripts/e2e_approval.sh / e2e_shared.sh / e2e_sso.sh   覆核、多副本、SSO 的端對端測試
  dev/keycloak/          本機試 SSO 用的 Keycloak（docker-compose + realm 設定）
  scripts/ui_check.js    瀏覽器檢查（Playwright）
  Dockerfile             image（預設含 Instant Client；--target slim 不含）
  deploy/helm/doris-loader/  Helm chart
```
