//! Minimal OCI (Oracle Call Interface) binding, loaded at runtime from libclntsh.
//!
//! Only calls that exist since Oracle 10g are used, so the same binary works with Instant
//! Client 11.2 / 12 / 19 / 21 / 23 (pick the client that supports your database version).
//! libclntsh is dlopen'ed, so building needs no Oracle SDK and cross-compiling is trivial.
#![allow(non_snake_case, clippy::too_many_arguments)]

use std::ffi::{c_char, c_void};
use std::ptr::null_mut;
use std::sync::OnceLock;

pub type Ptr = *mut c_void;
type Sword = i32;

pub const OCI_SUCCESS: Sword = 0;
pub const OCI_SUCCESS_WITH_INFO: Sword = 1;
pub const OCI_NO_DATA: Sword = 100;

pub const OCI_DEFAULT: u32 = 0;
pub const OCI_THREADED: u32 = 1;
pub const OCI_HTYPE_ENV: u32 = 1;
pub const OCI_HTYPE_ERROR: u32 = 2;
pub const OCI_HTYPE_SVCCTX: u32 = 3;
pub const OCI_HTYPE_STMT: u32 = 4;
pub const OCI_HTYPE_SERVER: u32 = 8;
pub const OCI_HTYPE_SESSION: u32 = 9;
pub const OCI_HTYPE_DEFINE: u32 = 6;
pub const SQLCS_NCHAR: u8 = 2;
pub const OCI_DTYPE_PARAM: u32 = 53;
pub const OCI_DTYPE_TIMESTAMP: u32 = 68;
pub const OCI_DTYPE_TIMESTAMP_TZ: u32 = 69;
pub const OCI_DTYPE_TIMESTAMP_LTZ: u32 = 70;

pub const OCI_ATTR_DATA_SIZE: u32 = 1;
pub const OCI_ATTR_DATA_TYPE: u32 = 2;
pub const OCI_ATTR_NAME: u32 = 4;
pub const OCI_ATTR_PRECISION: u32 = 5;
pub const OCI_ATTR_IS_NULL: u32 = 7;
pub const OCI_ATTR_SCALE: u32 = 6;
pub const OCI_ATTR_SERVER: u32 = 6;
pub const OCI_ATTR_SESSION: u32 = 7;
pub const OCI_ATTR_PREFETCH_ROWS: u32 = 11;
pub const OCI_ATTR_PREFETCH_MEMORY: u32 = 13;
pub const OCI_ATTR_PARAM_COUNT: u32 = 18;
pub const OCI_ATTR_USERNAME: u32 = 22;
pub const OCI_ATTR_PASSWORD: u32 = 23;
pub const OCI_ATTR_CHARSET_FORM: u32 = 32;
pub const OCI_ATTR_ROWS_FETCHED: u32 = 197;

pub const OCI_CRED_RDBMS: u32 = 1;
pub const OCI_NTV_SYNTAX: u32 = 1;
pub const OCI_DESCRIBE_ONLY: u32 = 0x10;
pub const OCI_FETCH_NEXT: u16 = 2;

// external (client side) data types
pub const SQLT_CHR: u16 = 1;
pub const SQLT_NUM: u16 = 2;
pub const SQLT_STR: u16 = 5;
pub const SQLT_DAT: u16 = 12;
pub const SQLT_BFLOAT: u16 = 21;
pub const SQLT_BDOUBLE: u16 = 22;
pub const SQLT_BIN: u16 = 23;
pub const SQLT_LVC: u16 = 94;
pub const SQLT_LVB: u16 = 95;
pub const SQLT_TIMESTAMP: u16 = 187;
pub const SQLT_TIMESTAMP_TZ: u16 = 188;
pub const SQLT_TIMESTAMP_LTZ: u16 = 232;

macro_rules! oci_api {
    ($( fn $name:ident($($ty:ty),*) -> $ret:ty; )*) => {
        pub struct Api { $( pub $name: unsafe extern "C" fn($($ty),*) -> $ret, )* _lib: libloading::Library }
        impl Api {
            unsafe fn load(lib: libloading::Library) -> std::result::Result<Api, String> {
                unsafe {
                    Ok(Api {
                        $( $name: *lib
                            .get::<unsafe extern "C" fn($($ty),*) -> $ret>(concat!(stringify!($name), "\0").as_bytes())
                            .map_err(|e| format!("{}: {e}", stringify!($name)))?, )*
                        _lib: lib,
                    })
                }
            }
        }
    };
}

oci_api! {
    fn OCIEnvNlsCreate(*mut Ptr, u32, Ptr, Ptr, Ptr, Ptr, usize, *mut Ptr, u16, u16) -> Sword;
    fn OCIHandleAlloc(Ptr, *mut Ptr, u32, usize, *mut Ptr) -> Sword;
    fn OCIHandleFree(Ptr, u32) -> Sword;
    fn OCIDescriptorAlloc(Ptr, *mut Ptr, u32, usize, *mut Ptr) -> Sword;
    fn OCIDescriptorFree(Ptr, u32) -> Sword;
    fn OCIErrorGet(Ptr, u32, *mut u8, *mut i32, *mut u8, u32, u32) -> Sword;
    fn OCIServerAttach(Ptr, Ptr, *const u8, i32, u32) -> Sword;
    fn OCIServerDetach(Ptr, Ptr, u32) -> Sword;
    fn OCIServerVersion(Ptr, Ptr, *mut u8, u32, u8) -> Sword;
    fn OCIAttrSet(Ptr, u32, Ptr, u32, u32, Ptr) -> Sword;
    fn OCIAttrGet(Ptr, u32, Ptr, *mut u32, u32, Ptr) -> Sword;
    fn OCISessionBegin(Ptr, Ptr, Ptr, u32, u32) -> Sword;
    fn OCISessionEnd(Ptr, Ptr, Ptr, u32) -> Sword;
    fn OCIStmtPrepare2(Ptr, *mut Ptr, Ptr, *const u8, u32, *const u8, u32, u32, u32) -> Sword;
    fn OCIStmtRelease(Ptr, Ptr, *const u8, u32, u32) -> Sword;
    fn OCIStmtExecute(Ptr, Ptr, Ptr, u32, u32, Ptr, Ptr, u32) -> Sword;
    fn OCIStmtFetch2(Ptr, Ptr, u32, u16, i32, u32) -> Sword;
    fn OCIParamGet(Ptr, u32, Ptr, *mut Ptr, u32) -> Sword;
    fn OCIDefineByPos(Ptr, *mut Ptr, Ptr, u32, Ptr, i32, u16, Ptr, *mut u16, *mut u16, u32) -> Sword;
    fn OCIBindByPos(Ptr, *mut Ptr, Ptr, u32, Ptr, i32, u16, Ptr, *mut u16, *mut u16, u32, *mut u32, u32) -> Sword;
    fn OCIDateTimeGetDate(Ptr, Ptr, Ptr, *mut i16, *mut u8, *mut u8) -> Sword;
    fn OCIDateTimeGetTime(Ptr, Ptr, Ptr, *mut u8, *mut u8, *mut u8, *mut u32) -> Sword;
    fn OCIDateTimeGetTimeZoneOffset(Ptr, Ptr, Ptr, *mut i8, *mut i8) -> Sword;
    fn OCINlsCharSetNameToId(Ptr, *const u8) -> u16;
    fn OCIClientVersion(*mut i32, *mut i32, *mut i32, *mut i32, *mut i32) -> ();
}

static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();

pub fn api() -> &'static Api {
    match API.get_or_init(|| {
        let names: Vec<String> = match std::env::var("OCI_LIB") {
            Ok(p) => vec![p],
            Err(_) if cfg!(target_os = "macos") => vec!["libclntsh.dylib".into()],
            Err(_) => vec!["libclntsh.so".into(), "libclntsh.so.19.1".into(), "libclntsh.so.23.1".into(),
                           "libclntsh.so.21.1".into(), "libclntsh.so.12.1".into(), "libclntsh.so.11.1".into()],
        };
        let mut last = String::new();
        for n in &names {
            match unsafe { libloading::Library::new(n) } {
                Ok(lib) => return unsafe { Api::load(lib) },
                Err(e) => last = format!("{n}: {e}"),
            }
        }
        Err(format!("cannot load Oracle client library ({last}); install Instant Client and set LD_LIBRARY_PATH or OCI_LIB"))
    }) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2)
        }
    }
}

pub fn client_version() -> String {
    let (mut a, mut b, mut c, mut d, mut e) = (0, 0, 0, 0, 0);
    unsafe { (api().OCIClientVersion)(&mut a, &mut b, &mut c, &mut d, &mut e) };
    format!("{a}.{b}.{c}.{d}.{e}")
}

#[derive(Debug)]
pub struct OciError {
    pub code: i32,
    pub msg: String,
}
impl std::fmt::Display for OciError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}
impl std::error::Error for OciError {}

pub type Result<T> = std::result::Result<T, OciError>;

/// Turns an OCI return code into a Result, reading the message from the error handle.
pub fn check(rc: Sword, err: Ptr, what: &str) -> Result<Sword> {
    match rc {
        OCI_SUCCESS | OCI_SUCCESS_WITH_INFO | OCI_NO_DATA => Ok(rc),
        _ => {
            let mut code = 0i32;
            let mut buf = [0u8; 2048];
            let r = if err.is_null() {
                -1
            } else {
                unsafe { (api().OCIErrorGet)(err, 1, null_mut(), &mut code, buf.as_mut_ptr(), buf.len() as u32, OCI_HTYPE_ERROR) }
            };
            let msg = if r == OCI_SUCCESS {
                let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                String::from_utf8_lossy(&buf[..n]).trim_end().to_string()
            } else {
                format!("OCI return code {rc}")
            };
            Err(OciError { code, msg: format!("{what}: {msg}") })
        }
    }
}

fn charset_id(cs: Option<&str>) -> Result<u16> {
    let Some(cs) = cs else { return Ok(0) };
    let a = api();
    // charset ids are looked up through an environment, so make a throwaway one
    let mut tmp: Ptr = null_mut();
    let rc = unsafe { (a.OCIEnvNlsCreate)(&mut tmp, OCI_DEFAULT, null_mut(), null_mut(), null_mut(), null_mut(), 0, null_mut(), 0, 0) };
    check(rc, null_mut(), "OCIEnvNlsCreate")?;
    let name = format!("{cs}\0");
    let id = unsafe { (a.OCINlsCharSetNameToId)(tmp, name.as_ptr()) };
    unsafe { (a.OCIHandleFree)(tmp, OCI_HTYPE_ENV) };
    if id == 0 {
        return Err(OciError { code: 0, msg: format!("unknown Oracle character set {cs}") });
    }
    Ok(id)
}

/// OCI environment. Created with OCI_THREADED: every thread uses its own error handle and
/// each connection lives on one thread at a time.
pub struct Env {
    pub h: Ptr,
}
unsafe impl Send for Env {}
unsafe impl Sync for Env {}

impl Env {
    /// `charset`: client character set for CHAR/VARCHAR2 (e.g. "AL32UTF8", "US7ASCII",
    /// "ZHT16BIG5"); `ncharset` the same for NCHAR/NVARCHAR2. None = from NLS_LANG.
    pub fn new(charset: Option<&str>, ncharset: Option<&str>) -> Result<Env> {
        let a = api();
        let (id, nid) = (charset_id(charset)?, charset_id(ncharset)?);
        let mut h: Ptr = null_mut();
        let rc = unsafe { (a.OCIEnvNlsCreate)(&mut h, OCI_THREADED, null_mut(), null_mut(), null_mut(), null_mut(), 0, null_mut(), id, nid) };
        check(rc, null_mut(), "OCIEnvNlsCreate")?;
        Ok(Env { h })
    }

    pub fn alloc(&self, htype: u32) -> Result<Ptr> {
        let mut h: Ptr = null_mut();
        let rc = unsafe { (api().OCIHandleAlloc)(self.h, &mut h, htype, 0, null_mut()) };
        check(rc, null_mut(), "OCIHandleAlloc")?;
        Ok(h)
    }

    pub fn error_handle(&self) -> Result<ErrHandle> {
        Ok(ErrHandle(self.alloc(OCI_HTYPE_ERROR)?))
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        unsafe { (api().OCIHandleFree)(self.h, OCI_HTYPE_ENV) };
    }
}

pub struct ErrHandle(pub Ptr);
unsafe impl Send for ErrHandle {}
impl Drop for ErrHandle {
    fn drop(&mut self) {
        unsafe { (api().OCIHandleFree)(self.0, OCI_HTYPE_ERROR) };
    }
}

pub struct Conn<'e> {
    pub env: &'e Env,
    pub err: ErrHandle,
    srv: Ptr,
    pub svc: Ptr,
    ses: Ptr,
}
unsafe impl Send for Conn<'_> {}

impl<'e> Conn<'e> {
    /// `dsn`: EZConnect "host:port/service", a TNS alias or a full (DESCRIPTION=...) string.
    pub fn connect(env: &'e Env, user: &str, password: &str, dsn: &str) -> Result<Conn<'e>> {
        let a = api();
        let err = env.error_handle()?;
        let e = err.0;
        let srv = env.alloc(OCI_HTYPE_SERVER)?;
        let svc = env.alloc(OCI_HTYPE_SVCCTX)?;
        let ses = env.alloc(OCI_HTYPE_SESSION)?;
        let mut conn = Conn { env, err, srv, svc, ses };
        unsafe {
            check((a.OCIServerAttach)(srv, e, dsn.as_ptr(), dsn.len() as i32, OCI_DEFAULT), e, "connect")?;
            check((a.OCIAttrSet)(svc, OCI_HTYPE_SVCCTX, srv, 0, OCI_ATTR_SERVER, e), e, "set server")?;
            check((a.OCIAttrSet)(ses, OCI_HTYPE_SESSION, user.as_ptr() as Ptr, user.len() as u32, OCI_ATTR_USERNAME, e), e, "set user")?;
            check((a.OCIAttrSet)(ses, OCI_HTYPE_SESSION, password.as_ptr() as Ptr, password.len() as u32, OCI_ATTR_PASSWORD, e), e, "set password")?;
            check((a.OCISessionBegin)(svc, e, ses, OCI_CRED_RDBMS, OCI_DEFAULT), e, "logon")
                .inspect_err(|_| conn.ses = null_mut())?;
            check((a.OCIAttrSet)(svc, OCI_HTYPE_SVCCTX, ses, 0, OCI_ATTR_SESSION, e), e, "set session")?;
        }
        Ok(conn)
    }

    pub fn server_version(&self) -> String {
        let mut buf = [0u8; 512];
        unsafe { (api().OCIServerVersion)(self.svc, self.err.0, buf.as_mut_ptr(), buf.len() as u32, OCI_HTYPE_SVCCTX as u8) };
        let n = buf.iter().position(|&b| b == 0).unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).replace('\n', " ")
    }

    pub fn prepare(&self, sql: &str) -> Result<Stmt<'_>> {
        let mut h: Ptr = null_mut();
        let rc = unsafe {
            (api().OCIStmtPrepare2)(self.svc, &mut h, self.err.0, sql.as_ptr(), sql.len() as u32, std::ptr::null(), 0, OCI_NTV_SYNTAX, OCI_DEFAULT)
        };
        check(rc, self.err.0, "prepare")?;
        Ok(Stmt { conn: self, h, defines: Vec::new(), binds: Vec::new() })
    }

    /// Runs a statement that returns no rows (ALTER SESSION ...).
    pub fn execute(&self, sql: &str) -> Result<()> {
        let st = self.prepare(sql)?;
        let rc = unsafe { (api().OCIStmtExecute)(self.svc, st.h, self.err.0, 1, 0, null_mut(), null_mut(), OCI_DEFAULT) };
        check(rc, self.err.0, sql).map(|_| ())
    }

    /// Small helper for control queries: every column fetched as text (max 4000 bytes).
    pub fn query_strings(&self, sql: &str, binds: &[&str]) -> Result<Vec<Vec<Option<String>>>> {
        let mut st = self.prepare(sql)?;
        let cols = st.describe()?;
        let mut bind_bufs: Vec<Vec<u8>> = binds.iter().map(|b| format!("{b}\0").into_bytes()).collect();
        for (i, b) in bind_bufs.iter_mut().enumerate() {
            st.bind_str(i as u32 + 1, b)?;
        }
        // control queries can return thousands of small rows (e.g. per-bucket aggregates)
        st.set_attr_u32(OCI_ATTR_PREFETCH_ROWS, 1000)?;
        const W: usize = 4000;
        let n = cols.len();
        let mut data = vec![0u8; n * W];
        let mut ind = vec![0i16; n];
        let mut len = vec![0u16; n];
        for i in 0..n {
            st.define(i as u32 + 1, data[i * W..].as_mut_ptr() as Ptr, W as i32, SQLT_CHR, &mut ind[i], &mut len[i])?;
        }
        st.execute(0)?;
        let mut out = Vec::new();
        while st.fetch(1)?.0 > 0 {
            out.push(
                (0..n)
                    .map(|i| (ind[i] != -1).then(|| String::from_utf8_lossy(&data[i * W..i * W + len[i] as usize]).into_owned()))
                    .collect(),
            );
        }
        Ok(out)
    }
}

impl Drop for Conn<'_> {
    fn drop(&mut self) {
        let a = api();
        unsafe {
            if !self.ses.is_null() {
                (a.OCISessionEnd)(self.svc, self.err.0, self.ses, OCI_DEFAULT);
            }
            (a.OCIServerDetach)(self.srv, self.err.0, OCI_DEFAULT);
            (a.OCIHandleFree)(self.ses, OCI_HTYPE_SESSION);
            (a.OCIHandleFree)(self.svc, OCI_HTYPE_SVCCTX);
            (a.OCIHandleFree)(self.srv, OCI_HTYPE_SERVER);
        }
    }
}

#[derive(Debug, Clone)]
pub struct ColumnDesc {
    pub name: String,
    pub data_type: u16,
    pub size: u16,
    pub precision: i16,
    pub scale: i8,
    pub charset_form: u8,
    pub nullable: bool,
}

pub struct Stmt<'c> {
    conn: &'c Conn<'c>,
    pub h: Ptr,
    defines: Vec<Ptr>,
    binds: Vec<Ptr>,
}
unsafe impl Send for Stmt<'_> {}

impl Stmt<'_> {
    fn e(&self) -> Ptr {
        self.conn.err.0
    }

    pub fn set_attr_u32(&self, attr: u32, mut v: u32) -> Result<()> {
        let rc = unsafe { (api().OCIAttrSet)(self.h, OCI_HTYPE_STMT, &mut v as *mut u32 as Ptr, 4, attr, self.e()) };
        check(rc, self.e(), "OCIAttrSet").map(|_| ())
    }

    /// Column metadata without fetching (execute in DESCRIBE_ONLY mode).
    pub fn describe(&mut self) -> Result<Vec<ColumnDesc>> {
        let a = api();
        let e = self.e();
        unsafe {
            check((a.OCIStmtExecute)(self.conn.svc, self.h, e, 0, 0, null_mut(), null_mut(), OCI_DESCRIBE_ONLY), e, "describe")?;
            let mut n = 0u32;
            check((a.OCIAttrGet)(self.h, OCI_HTYPE_STMT, &mut n as *mut u32 as Ptr, null_mut(), OCI_ATTR_PARAM_COUNT, e), e, "param count")?;
            let mut cols = Vec::with_capacity(n as usize);
            for pos in 1..=n {
                let mut p: Ptr = null_mut();
                check((a.OCIParamGet)(self.h, OCI_HTYPE_STMT, e, &mut p, pos), e, "OCIParamGet")?;
                let mut dt = 0u16;
                let mut size = 0u16;
                let mut prec = 0i16;
                let mut scale = 0i8;
                let mut form = 0u8;
                let mut is_null = 1u8;
                let mut name_p: *mut c_char = null_mut();
                let mut name_len = 0u32;
                check((a.OCIAttrGet)(p, OCI_DTYPE_PARAM, &mut dt as *mut u16 as Ptr, null_mut(), OCI_ATTR_DATA_TYPE, e), e, "type")?;
                check((a.OCIAttrGet)(p, OCI_DTYPE_PARAM, &mut size as *mut u16 as Ptr, null_mut(), OCI_ATTR_DATA_SIZE, e), e, "size")?;
                check((a.OCIAttrGet)(p, OCI_DTYPE_PARAM, &mut prec as *mut i16 as Ptr, null_mut(), OCI_ATTR_PRECISION, e), e, "precision")?;
                check((a.OCIAttrGet)(p, OCI_DTYPE_PARAM, &mut scale as *mut i8 as Ptr, null_mut(), OCI_ATTR_SCALE, e), e, "scale")?;
                check((a.OCIAttrGet)(p, OCI_DTYPE_PARAM, &mut form as *mut u8 as Ptr, null_mut(), OCI_ATTR_CHARSET_FORM, e), e, "form")?;
                check((a.OCIAttrGet)(p, OCI_DTYPE_PARAM, &mut is_null as *mut u8 as Ptr, null_mut(), OCI_ATTR_IS_NULL, e), e, "is_null")?;
                check((a.OCIAttrGet)(p, OCI_DTYPE_PARAM, &mut name_p as *mut *mut c_char as Ptr, &mut name_len, OCI_ATTR_NAME, e), e, "name")?;
                let name = String::from_utf8_lossy(std::slice::from_raw_parts(name_p as *const u8, name_len as usize)).into_owned();
                (a.OCIDescriptorFree)(p, OCI_DTYPE_PARAM);
                cols.push(ColumnDesc { name, data_type: dt, size, precision: prec, scale, charset_form: form, nullable: is_null != 0 });
            }
            Ok(cols)
        }
    }

    /// Binds a NUL-terminated string; `buf` must stay alive and unmoved until execute.
    pub fn bind_str(&mut self, pos: u32, buf: &mut [u8]) -> Result<()> {
        let mut b: Ptr = null_mut();
        let rc = unsafe {
            (api().OCIBindByPos)(self.h, &mut b, self.e(), pos, buf.as_mut_ptr() as Ptr, buf.len() as i32, SQLT_STR,
                                 null_mut(), null_mut(), null_mut(), 0, null_mut(), OCI_DEFAULT)
        };
        check(rc, self.e(), "bind")?;
        self.binds.push(b);
        Ok(())
    }

    /// (Re)defines output column `pos` to an array of buffers. Calling it again for the same
    /// position reuses the define handle and just points OCI at new memory, which is how
    /// fetch buffers are swapped between fetches.
    pub fn define(&mut self, pos: u32, buf: Ptr, width: i32, dty: u16, ind: *mut i16, rlen: *mut u16) -> Result<()> {
        let idx = pos as usize - 1;
        if self.defines.len() <= idx {
            self.defines.resize(idx + 1, null_mut());
        }
        let rc = unsafe {
            (api().OCIDefineByPos)(self.h, &mut self.defines[idx], self.e(), pos, buf, width, dty, ind as Ptr, rlen, null_mut(), OCI_DEFAULT)
        };
        check(rc, self.e(), "define").map(|_| ())
    }

    /// NCHAR/NVARCHAR2/NCLOB: ask for the data in the national client charset (--nchar-charset)
    /// instead of the normal one; without this OCI converts it to the CHAR client charset.
    pub fn define_nchar(&mut self, pos: u32) -> Result<()> {
        let mut form = SQLCS_NCHAR;
        let d = self.defines[pos as usize - 1];
        let rc = unsafe { (api().OCIAttrSet)(d, OCI_HTYPE_DEFINE, &mut form as *mut u8 as Ptr, 0, OCI_ATTR_CHARSET_FORM, self.e()) };
        check(rc, self.e(), "set charset form").map(|_| ())
    }

    /// Executes a query; `prefetch` rows come back with the execute round trip.
    pub fn execute(&mut self, prefetch: u32) -> Result<()> {
        let rc = unsafe { (api().OCIStmtExecute)(self.conn.svc, self.h, self.e(), prefetch, 0, null_mut(), null_mut(), OCI_DEFAULT) };
        check(rc, self.e(), "execute").map(|_| ())
    }

    /// Fetches up to `n` rows into the defined buffers: (rows that arrived, cursor finished).
    pub fn fetch(&mut self, n: u32) -> Result<(u32, bool)> {
        let rc = unsafe { (api().OCIStmtFetch2)(self.h, self.e(), n, OCI_FETCH_NEXT, 0, OCI_DEFAULT) };
        let rc = check(rc, self.e(), "fetch")?;
        let mut got = 0u32;
        unsafe { (api().OCIAttrGet)(self.h, OCI_HTYPE_STMT, &mut got as *mut u32 as Ptr, null_mut(), OCI_ATTR_ROWS_FETCHED, self.e()) };
        Ok((got, rc == OCI_NO_DATA))
    }
}

impl Drop for Stmt<'_> {
    fn drop(&mut self) {
        unsafe { (api().OCIStmtRelease)(self.h, self.e(), std::ptr::null(), 0, OCI_DEFAULT) };
    }
}

/// OCIDateTime descriptors used as define buffers for TIMESTAMP columns.
pub struct DateTimes {
    pub ptrs: Vec<Ptr>,
    dtype: u32,
}
unsafe impl Send for DateTimes {}

impl DateTimes {
    pub fn new(env: &Env, dtype: u32, n: usize) -> Result<DateTimes> {
        let mut ptrs = vec![null_mut(); n];
        for p in ptrs.iter_mut() {
            let rc = unsafe { (api().OCIDescriptorAlloc)(env.h, p, dtype, 0, null_mut()) };
            check(rc, null_mut(), "OCIDescriptorAlloc")?;
        }
        Ok(DateTimes { ptrs, dtype })
    }
}

impl Drop for DateTimes {
    fn drop(&mut self) {
        for p in &self.ptrs {
            unsafe { (api().OCIDescriptorFree)(*p, self.dtype) };
        }
    }
}

/// (year, month, day, hour, minute, second, nanosecond) of an OCIDateTime.
#[inline]
pub fn datetime_parts(env: Ptr, err: Ptr, dt: Ptr) -> Result<(i16, u8, u8, u8, u8, u8, u32)> {
    let a = api();
    let (mut y, mut mo, mut d, mut h, mut mi, mut s, mut ns) = (0i16, 0u8, 0u8, 0u8, 0u8, 0u8, 0u32);
    unsafe {
        check((a.OCIDateTimeGetDate)(env, err, dt, &mut y, &mut mo, &mut d), err, "OCIDateTimeGetDate")?;
        check((a.OCIDateTimeGetTime)(env, err, dt, &mut h, &mut mi, &mut s, &mut ns), err, "OCIDateTimeGetTime")?;
    }
    Ok((y, mo, d, h, mi, s, ns))
}

/// UTC offset of a TIMESTAMP WITH (LOCAL) TIME ZONE value, in minutes (DST-aware for named
/// regions such as America/New_York).
#[inline]
pub fn datetime_tz_offset(env: Ptr, err: Ptr, dt: Ptr) -> Result<i32> {
    let (mut h, mut m) = (0i8, 0i8);
    unsafe { check((api().OCIDateTimeGetTimeZoneOffset)(env, err, dt, &mut h, &mut m), err, "OCIDateTimeGetTimeZoneOffset")? };
    // -05:30 comes back as (-5, -30); be lenient if only the hour carries the sign
    let m = if h < 0 && m > 0 { -m } else { m };
    Ok(h as i32 * 60 + m as i32)
}
