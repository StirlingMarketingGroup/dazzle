use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Printer {
    pub name: String,
    pub is_default: bool,
    /// The Windows driver name. Empty on other platforms.
    #[serde(skip)]
    pub model: String,
    /// Windows shows the printer as offline, as it does for an unplugged USB printer.
    /// Always false on other platforms.
    #[serde(skip)]
    pub offline: bool,
}

// ─── macOS / Linux ──────────────────────────────────────────────────────────

#[cfg(not(target_os = "windows"))]
mod platform {
    use super::Printer;
    use std::process::Command;

    /// Discover printers using `lpstat` (macOS/Linux).
    pub fn discover() -> Result<Vec<Printer>, String> {
        let output = Command::new("lpstat")
            .arg("-p")
            .output()
            .map_err(|e| format!("Failed to run lpstat: {e}"))?;

        // No printers configured returns non-zero — that's fine, just empty list
        if !output.status.success() {
            return Ok(vec![]);
        }

        let stdout = String::from_utf8_lossy(&output.stdout);

        let default_printer = Command::new("lpstat")
            .arg("-d")
            .output()
            .ok()
            .and_then(|o| {
                let s = String::from_utf8_lossy(&o.stdout).to_string();
                s.split(": ").nth(1).map(|s| s.trim().to_string())
            });

        let printers = stdout
            .lines()
            .filter_map(|line| {
                // lpstat -p output: "printer NAME is idle." or "printer NAME disabled ..."
                let name = line
                    .strip_prefix("printer ")?
                    .split_whitespace()
                    .next()?
                    .to_string();
                let is_default = default_printer.as_deref() == Some(&name);
                Some(Printer {
                    name,
                    is_default,
                    model: String::new(),
                    offline: false,
                })
            })
            .collect();

        Ok(printers)
    }

    /// Send raw bytes to a printer using `lp -o raw` (macOS/Linux).
    pub fn send_raw(printer: &str, data: &[u8]) -> Result<Option<QueuedJob>, String> {
        use std::io::Write;

        let mut child = Command::new("lp")
            .args(["-d", printer, "-o", "raw"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed to spawn lp: {e}"))?;

        child
            .stdin
            .take()
            .unwrap()
            .write_all(data)
            .map_err(|e| format!("Failed to write to lp: {e}"))?;

        let output = child
            .wait_with_output()
            .map_err(|e| format!("Failed to wait for lp: {e}"))?;

        if output.status.success() {
            Ok(None)
        } else {
            Err(format!(
                "lp failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ))
        }
    }

    /// `lp` hands the job to CUPS and Dazzle does not follow it there, so no value of this type exists.
    pub enum QueuedJob {}

    impl QueuedJob {
        pub fn wait(&mut self, _timeout: std::time::Duration) -> super::QueueState {
            match *self {}
        }
    }
}

// ─── Windows ────────────────────────────────────────────────────────────────

#[cfg(target_os = "windows")]
mod platform {
    use super::Printer;
    use std::ffi::c_void;
    use windows::core::{HSTRING, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{
        GetLastError, ERROR_INVALID_PARAMETER, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Graphics::Printing::{
        ClosePrinter, EndDocPrinter, EndPagePrinter, EnumPrintersW,
        FindClosePrinterChangeNotification, FindFirstPrinterChangeNotification,
        FindNextPrinterChangeNotification, FreePrinterNotifyInfo, GetDefaultPrinterW, GetJobW,
        GetPrinterW, OpenPrinterW, StartDocPrinterW, StartPagePrinter, WritePrinter, DOC_INFO_1W,
        JOB_INFO_1W, JOB_NOTIFY_FIELD_STATUS, JOB_NOTIFY_TYPE, JOB_STATUS_BLOCKED_DEVQ,
        JOB_STATUS_DELETED, JOB_STATUS_DELETING, JOB_STATUS_ERROR, JOB_STATUS_OFFLINE,
        JOB_STATUS_PAPEROUT, JOB_STATUS_PAUSED, JOB_STATUS_PRINTED, JOB_STATUS_USER_INTERVENTION,
        PRINTER_ATTRIBUTE_WORK_OFFLINE, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL,
        PRINTER_HANDLE, PRINTER_INFO_2W, PRINTER_NOTIFY_INFO, PRINTER_NOTIFY_INFO_DATA,
        PRINTER_NOTIFY_INFO_DISCARDED, PRINTER_NOTIFY_OPTIONS, PRINTER_NOTIFY_OPTIONS_TYPE,
        PRINTER_STATUS_DOOR_OPEN, PRINTER_STATUS_ERROR, PRINTER_STATUS_NOT_AVAILABLE,
        PRINTER_STATUS_OFFLINE, PRINTER_STATUS_PAPER_JAM, PRINTER_STATUS_PAPER_OUT,
        PRINTER_STATUS_PAUSED, PRINTER_STATUS_USER_INTERVENTION,
    };
    use windows::Win32::System::Threading::WaitForSingleObject;

    /// Discover printers via the Win32 `EnumPrintersW` API.
    pub fn discover() -> Result<Vec<Printer>, String> {
        let default_name = get_default_printer_name();

        // First call: determine required buffer size.
        let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
        let mut bytes_needed: u32 = 0;
        let mut count: u32 = 0;

        unsafe {
            let _ = EnumPrintersW(
                flags,
                None,
                2, // level 2 → PRINTER_INFO_2W
                None,
                &mut bytes_needed,
                &mut count,
            );
        }

        if bytes_needed == 0 {
            return Ok(vec![]);
        }

        // Second call: fill the buffer.
        let mut buf: Vec<u8> = vec![0u8; bytes_needed as usize];
        unsafe {
            EnumPrintersW(
                flags,
                None,
                2,
                Some(&mut buf),
                &mut bytes_needed,
                &mut count,
            )
            .map_err(|e| format!("EnumPrintersW failed: {e}"))?;
        }

        let infos = unsafe {
            std::slice::from_raw_parts(buf.as_ptr() as *const PRINTER_INFO_2W, count as usize)
        };

        let printers = infos
            .iter()
            .filter_map(|info| {
                let name = unsafe { info.pPrinterName.to_string().ok()? };
                // A missing driver name is not a reason to hide the printer.
                let model = unsafe {
                    if info.pDriverName.is_null() {
                        String::new()
                    } else {
                        info.pDriverName.to_string().unwrap_or_default()
                    }
                };
                let is_default = default_name.as_deref() == Some(name.as_str());
                let offline = info.Attributes & PRINTER_ATTRIBUTE_WORK_OFFLINE != 0
                    || info.Status & PRINTER_STATUS_OFFLINE != 0;
                Some(Printer {
                    name,
                    is_default,
                    model,
                    offline,
                })
            })
            .collect();

        Ok(printers)
    }

    /// The spooler's reports of every status a printer's jobs get.
    ///
    /// A read of the queue cannot tell a printed job from a deleted one: both leave
    /// the queue within milliseconds. The spooler reports `JOB_STATUS_PRINTED` before
    /// it removes a printed job, and `JOB_STATUS_DELETING` alone for a deleted one.
    struct Watch {
        printer: PRINTER_HANDLE,
        changes: HANDLE,
    }

    impl Watch {
        fn start(printer: &HSTRING) -> Option<Watch> {
            let mut handle = PRINTER_HANDLE::default();
            unsafe { OpenPrinterW(PCWSTR(printer.as_ptr()), &mut handle, None) }.ok()?;

            let mut field = JOB_NOTIFY_FIELD_STATUS as u16;
            let mut job_fields = PRINTER_NOTIFY_OPTIONS_TYPE {
                Type: JOB_NOTIFY_TYPE as u16,
                Count: 1,
                pFields: &mut field,
                ..Default::default()
            };
            let options = PRINTER_NOTIFY_OPTIONS {
                Version: 2,
                Flags: 0,
                Count: 1,
                pTypes: &mut job_fields,
            };
            let changes = unsafe {
                FindFirstPrinterChangeNotification(
                    handle,
                    // No change filter: the options alone ask for each job's status.
                    0,
                    0,
                    Some(&options as *const PRINTER_NOTIFY_OPTIONS as *const c_void),
                )
            };
            if changes.is_invalid() {
                unsafe {
                    let _ = ClosePrinter(handle);
                }
                return None;
            }
            Some(Watch {
                printer: handle,
                changes,
            })
        }

        /// Wait up to `timeout` for a report of one job, and return the status bits
        /// it holds: 0 when none came. `None` means the watch has ended.
        fn statuses(&self, job_id: u32, timeout: std::time::Duration) -> Option<u32> {
            let deadline = std::time::Instant::now() + timeout;
            loop {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                let waited = unsafe { WaitForSingleObject(self.changes, left.as_millis() as u32) };
                if waited == WAIT_TIMEOUT {
                    return Some(0);
                }
                if waited != WAIT_OBJECT_0 {
                    return None;
                }

                // This call also resets the signal, so it runs for a report of another job too.
                let mut info: *mut c_void = std::ptr::null_mut();
                let read = unsafe {
                    FindNextPrinterChangeNotification(self.changes, None, None, Some(&mut info))
                };
                if !read.as_bool() {
                    return None;
                }
                if info.is_null() {
                    continue;
                }

                let info = info as *const PRINTER_NOTIFY_INFO;
                let (bits, lost) = unsafe {
                    // `aData` is declared with one entry and holds `Count` of them.
                    let entries = std::slice::from_raw_parts(
                        std::ptr::addr_of!((*info).aData).cast::<PRINTER_NOTIFY_INFO_DATA>(),
                        (*info).Count as usize,
                    );
                    let bits = entries
                        .iter()
                        .filter(|entry| {
                            entry.Type == JOB_NOTIFY_TYPE as u16
                                && entry.Field == JOB_NOTIFY_FIELD_STATUS as u16
                                && entry.Id == job_id
                        })
                        .map(|entry| entry.NotifyData.adwData[0])
                        .reduce(|bits, status| bits | status);
                    // The spooler lost reports, and sends no more on this handle.
                    let lost = (*info).Flags & PRINTER_NOTIFY_INFO_DISCARDED != 0;
                    let _ = FreePrinterNotifyInfo(info);
                    (bits, lost)
                };
                if lost {
                    return None;
                }
                // A report of other jobs alone does not end the wait: every job of a
                // batch of labels gets every report of the batch.
                if let Some(bits) = bits {
                    return Some(bits);
                }
            }
        }
    }

    // Any thread may use a spooler handle.
    unsafe impl Send for Watch {}

    impl Drop for Watch {
        fn drop(&mut self) {
            unsafe {
                let _ = FindClosePrinterChangeNotification(self.changes);
                let _ = ClosePrinter(self.printer);
            }
        }
    }

    /// The job's own status bits that keep it from printing, and what each one shows as.
    const JOB_PROBLEMS: [(u32, &str); 5] = [
        (JOB_STATUS_PAUSED, "Paused in the print queue"),
        (JOB_STATUS_OFFLINE, "Printer offline"),
        (JOB_STATUS_PAPEROUT, "Printer out of labels"),
        (JOB_STATUS_USER_INTERVENTION, "Printer needs attention"),
        (JOB_STATUS_ERROR | JOB_STATUS_BLOCKED_DEVQ, "Printer error"),
    ];

    /// The same for the printer's status bits. A waiting job has no bit of its own
    /// when its printer is paused or offline.
    const PRINTER_PROBLEMS: [(u32, &str); 6] = [
        (
            PRINTER_STATUS_OFFLINE | PRINTER_STATUS_NOT_AVAILABLE,
            "Printer offline",
        ),
        (PRINTER_STATUS_PAUSED, "Printer paused"),
        (PRINTER_STATUS_PAPER_OUT, "Printer out of labels"),
        (PRINTER_STATUS_DOOR_OPEN, "Printer door open"),
        (PRINTER_STATUS_USER_INTERVENTION, "Printer needs attention"),
        (
            PRINTER_STATUS_ERROR | PRINTER_STATUS_PAPER_JAM,
            "Printer error",
        ),
    ];

    /// The status bits of a job that is leaving the queue. A printed job has
    /// `JOB_STATUS_PRINTED` too, and a job that someone deleted has these alone.
    const DELETED: u32 = JOB_STATUS_DELETING | JOB_STATUS_DELETED;

    /// A read can find a job gone before the watch has said why. This is how long
    /// the job's last report gets to arrive.
    const LAST_REPORT_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

    /// What one read of the queue finds of a job.
    enum JobRead {
        InQueue {
            status: u32,
            position: u32,
        },
        /// The spooler no longer has the job.
        Gone,
        /// The read failed for another reason, so the job may still be in the queue.
        Unreadable,
    }

    fn read_job(handle: PRINTER_HANDLE, id: u32) -> JobRead {
        // The first call only asks for the size, so it fails for a job that exists too.
        let mut needed = 0u32;
        unsafe {
            let _ = GetJobW(handle, id, 1, None, &mut needed);
        }
        let mut buffer = vec![0u8; needed as usize];
        if !unsafe { GetJobW(handle, id, 1, Some(&mut buffer), &mut needed) }.as_bool() {
            // The spooler answers "invalid parameter" for a job ID it no longer has.
            return if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER {
                JobRead::Gone
            } else {
                JobRead::Unreadable
            };
        }
        if buffer.len() < std::mem::size_of::<JOB_INFO_1W>() {
            return JobRead::Unreadable;
        }
        let info = unsafe { std::ptr::read_unaligned(buffer.as_ptr() as *const JOB_INFO_1W) };
        JobRead::InQueue {
            status: info.Status,
            position: info.Position,
        }
    }

    fn printer_problem(handle: PRINTER_HANDLE) -> Option<&'static str> {
        let mut needed = 0u32;
        unsafe {
            let _ = GetPrinterW(handle, 2, None, &mut needed);
        }
        let mut buffer = vec![0u8; needed as usize];
        unsafe { GetPrinterW(handle, 2, Some(&mut buffer), &mut needed) }.ok()?;
        if buffer.len() < std::mem::size_of::<PRINTER_INFO_2W>() {
            return None;
        }
        let info = unsafe { std::ptr::read_unaligned(buffer.as_ptr() as *const PRINTER_INFO_2W) };
        if info.Attributes & PRINTER_ATTRIBUTE_WORK_OFFLINE != 0 {
            return Some("Printer offline");
        }
        PRINTER_PROBLEMS
            .iter()
            .find(|(mask, _)| info.Status & mask != 0)
            .map(|(_, reason)| *reason)
    }

    /// A job in the Windows print queue.
    pub struct QueuedJob {
        printer: HSTRING,
        id: u32,
        /// Every JOB_STATUS_* bit the queue has given the job.
        seen: u32,
        /// `None` when Windows gave no watch, or the watch ended. The job is then
        /// followed by reads alone, and one deleted from the queue shows as printed.
        watch: Option<Watch>,
    }

    impl QueuedJob {
        /// Wait up to `timeout` for the watch to report, and keep the job's status bits.
        fn listen(&mut self, timeout: std::time::Duration) {
            let Some(watch) = &self.watch else {
                std::thread::sleep(timeout);
                return;
            };
            match watch.statuses(self.id, timeout) {
                Some(bits) => self.seen |= bits,
                None => {
                    log::warn!(
                        "Windows ended the watch on the print queue of {}: a job deleted from the queue will show as printed",
                        self.printer.display()
                    );
                    self.watch = None;
                }
            }
        }

        /// What became of the job, once the queue has said it printed or someone deleted it.
        fn ended(&self) -> Option<super::QueueState> {
            if self.seen & JOB_STATUS_PRINTED != 0 {
                Some(super::QueueState::Printed)
            } else if self.seen & DELETED != 0 {
                Some(super::QueueState::Cancelled)
            } else {
                None
            }
        }

        /// Wait up to `timeout` for news of the job, then say what the queue says of it.
        pub fn wait(&mut self, timeout: std::time::Duration) -> super::QueueState {
            self.listen(timeout);
            if let Some(ended) = self.ended() {
                return ended;
            }

            // A handle opened for each read still works after the spooler restarts.
            let mut handle = PRINTER_HANDLE::default();
            if unsafe { OpenPrinterW(PCWSTR(self.printer.as_ptr()), &mut handle, None) }.is_err() {
                return super::QueueState::Waiting {
                    position: None,
                    problem: Some("Windows cannot reach the printer"),
                };
            }
            let state = match read_job(handle, self.id) {
                JobRead::InQueue { status, position } => {
                    self.seen |= status;
                    super::QueueState::Waiting {
                        // The queue gives 0 when it does not say.
                        position: (position != 0).then_some(position),
                        problem: JOB_PROBLEMS
                            .iter()
                            .find(|(mask, _)| status & mask != 0)
                            .map(|(_, reason)| *reason)
                            .or_else(|| printer_problem(handle)),
                    }
                }
                JobRead::Unreadable => super::QueueState::Waiting {
                    position: None,
                    problem: None,
                },
                JobRead::Gone => {
                    let deadline = std::time::Instant::now() + LAST_REPORT_WAIT;
                    while self.watch.is_some() && self.ended().is_none() {
                        let left = deadline.saturating_duration_since(std::time::Instant::now());
                        if left.is_zero() {
                            break;
                        }
                        self.listen(left);
                    }
                    // It left the queue, and nothing said it was deleted.
                    super::QueueState::Printed
                }
            };
            unsafe {
                let _ = ClosePrinter(handle);
            }
            self.ended().unwrap_or(state)
        }
    }

    /// Send raw bytes to a named printer via the Win32 spooler API.
    pub fn send_raw(printer: &str, data: &[u8]) -> Result<Option<QueuedJob>, String> {
        let printer_hstring = HSTRING::from(printer);
        let mut handle = PRINTER_HANDLE::default();

        // Open the printer.
        unsafe {
            OpenPrinterW(PCWSTR(printer_hstring.as_ptr()), &mut handle, None)
                .map_err(|e| format!("OpenPrinterW failed: {e}"))?;
        }

        // The watch must exist before the job does, so no status of the job is missed.
        let watch = Watch::start(&printer_hstring);
        if watch.is_none() {
            log::warn!(
                "Windows gave no watch on the print queue of {printer}: a job deleted from the queue will show as printed"
            );
        }

        // Guard to ensure ClosePrinter runs even on early errors.
        let result = (|| -> Result<u32, String> {
            // DOC_INFO_1W fields are PWSTR. We cast from HSTRING's const pointer;
            // the spooler only reads through these pointers so this is safe.
            let doc_name = HSTRING::from("Dazzle Raw Print");
            let datatype = HSTRING::from("RAW");

            let doc_info = DOC_INFO_1W {
                pDocName: PWSTR(doc_name.as_ptr() as *mut u16),
                pOutputFile: PWSTR::null(),
                pDatatype: PWSTR(datatype.as_ptr() as *mut u16),
            };

            // StartDocPrinterW returns a job ID (non-zero on success).
            let job_id = unsafe { StartDocPrinterW(handle, 1, &doc_info) };
            if job_id == 0 {
                return Err("StartDocPrinterW failed (returned 0)".into());
            }

            unsafe {
                StartPagePrinter(handle)
                    .ok()
                    .map_err(|e| format!("StartPagePrinter failed: {e}"))?;
            }

            // Write the data in full.
            let mut bytes_written: u32 = 0;
            unsafe {
                WritePrinter(
                    handle,
                    data.as_ptr() as *const c_void,
                    data.len() as u32,
                    &mut bytes_written,
                )
                .ok()
                .map_err(|e| format!("WritePrinter failed: {e}"))?;
            }

            if (bytes_written as usize) != data.len() {
                return Err(format!(
                    "WritePrinter: only wrote {bytes_written} of {} bytes",
                    data.len()
                ));
            }

            unsafe {
                EndPagePrinter(handle)
                    .ok()
                    .map_err(|e| format!("EndPagePrinter failed: {e}"))?;
                EndDocPrinter(handle)
                    .ok()
                    .map_err(|e| format!("EndDocPrinter failed: {e}"))?;
            }

            Ok(job_id)
        })();

        unsafe {
            let _ = ClosePrinter(handle);
        }

        result.map(|id| {
            Some(QueuedJob {
                printer: printer_hstring,
                id,
                seen: 0,
                watch,
            })
        })
    }

    /// Retrieve the name of the default printer, if any.
    fn get_default_printer_name() -> Option<String> {
        // First call: get required buffer length (in chars, including null).
        let mut len: u32 = 0;
        unsafe {
            let _ = GetDefaultPrinterW(None, &mut len);
        }

        if len == 0 {
            return None;
        }

        let mut buf: Vec<u16> = vec![0u16; len as usize];
        let ok = unsafe { GetDefaultPrinterW(Some(PWSTR(buf.as_mut_ptr())), &mut len) };

        if !ok.as_bool() {
            return None;
        }

        // Trim the trailing null.
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16(&buf[..end]).ok()
    }
}

// ─── Public re-exports ──────────────────────────────────────────────────────

pub fn discover() -> Result<Vec<Printer>, String> {
    platform::discover()
}

/// What the system's print queue says of a job that `send_raw` left there.
// Only the Windows queue is followed, so no other platform builds a value.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Debug)]
pub enum QueueState {
    /// Still in the queue. `position` is 1 for the job that prints next, and
    /// `None` when the queue does not say. `problem` is what the queue reports,
    /// such as "Printer offline".
    Waiting {
        position: Option<u32>,
        problem: Option<&'static str>,
    },
    /// It printed.
    Printed,
    /// Someone deleted it from the queue before it printed.
    Cancelled,
}

pub use platform::QueuedJob;

/// Send raw bytes to a printer. `Some` is the job in the system's print queue,
/// for the caller to follow. `None` means the system gives no job to follow.
pub fn send_raw(printer: &str, data: &[u8]) -> Result<Option<QueuedJob>, String> {
    platform::send_raw(printer, data)
}

/// Windows cannot say which printers speak ZPL, so go by the name and the driver:
/// Zebra's drivers and Bixolon's label printers.
const ZPL_MARKS: [&str; 4] = ["zpl", "zebra", "zdesigner", "bixolon"];

pub fn looks_like_zpl(printer: &Printer) -> bool {
    let name = printer.name.to_lowercase();
    let model = printer.model.to_lowercase();
    ZPL_MARKS
        .iter()
        .any(|mark| name.contains(mark) || model.contains(mark))
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PrinterSource {
    /// An administrator set it for this PC.
    Policy,
    /// This user chose it in the window.
    User,
    /// Dazzle picked it.
    Automatic,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PrinterChoice {
    pub name: String,
    pub source: PrinterSource,
}

/// The printer a job goes to when the request names none.
pub fn choice(selected: Option<&str>) -> Result<Option<PrinterChoice>, String> {
    if let Some(name) = crate::policy::printer() {
        return Ok(Some(PrinterChoice {
            name,
            source: PrinterSource::Policy,
        }));
    }

    Ok(choose_from(selected, &discover()?))
}

fn choose_from(selected: Option<&str>, printers: &[Printer]) -> Option<PrinterChoice> {
    if let Some(name) = selected {
        if printers.iter().any(|printer| printer.name == name) {
            return Some(PrinterChoice {
                name: name.to_string(),
                source: PrinterSource::User,
            });
        }
    }

    let printer = printers
        .iter()
        .filter(|printer| looks_like_zpl(printer))
        // A USB printer moved to another port leaves its old queue behind, offline.
        .min_by_key(|printer| (printer.offline, printer.name.to_lowercase()))
        .or_else(|| printers.iter().find(|printer| printer.is_default))
        .or_else(|| printers.first())?;
    Some(PrinterChoice {
        name: printer.name.clone(),
        source: PrinterSource::Automatic,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printer(name: &str, is_default: bool, model: &str) -> Printer {
        Printer {
            name: name.to_string(),
            is_default,
            model: model.to_string(),
            offline: false,
        }
    }

    #[test]
    fn looks_like_zpl_matches_a_zebra_name() {
        assert!(looks_like_zpl(&printer("Zebra ZP 450", false, "")));
    }

    #[test]
    fn looks_like_zpl_matches_a_zdesigner_driver() {
        assert!(looks_like_zpl(&printer(
            "Shipping",
            false,
            "ZDesigner ZD420-203dpi ZPL"
        )));
    }

    #[test]
    fn looks_like_zpl_matches_a_bixolon_name() {
        assert!(looks_like_zpl(&printer(
            "BIXOLON SRP-770III - BPL-Z",
            false,
            ""
        )));
        assert!(looks_like_zpl(&printer("Bixolon SRP-770III", false, "")));
    }

    #[test]
    fn looks_like_zpl_rejects_an_office_printer() {
        assert!(!looks_like_zpl(&printer(
            "Brother HL-L2350DW series Printer",
            false,
            ""
        )));
        assert!(!looks_like_zpl(&printer(
            "Microsoft Print to PDF",
            false,
            ""
        )));
    }

    #[test]
    fn choose_from_uses_the_installed_printer_the_user_chose() {
        let printers = [
            printer("HP LaserJet", true, ""),
            printer("Zebra ZP 450", false, ""),
        ];

        assert_eq!(
            choose_from(Some("HP LaserJet"), &printers),
            Some(PrinterChoice {
                name: "HP LaserJet".to_string(),
                source: PrinterSource::User,
            })
        );
    }

    #[test]
    fn choose_from_falls_to_automatic_when_the_choice_is_not_installed() {
        let printers = [
            printer("HP LaserJet", true, ""),
            printer("Zebra ZP 450", false, ""),
        ];

        assert_eq!(
            choose_from(Some("Warehouse Zebra"), &printers),
            Some(PrinterChoice {
                name: "Zebra ZP 450".to_string(),
                source: PrinterSource::Automatic,
            })
        );
    }

    #[test]
    fn choose_from_prefers_a_zpl_printer_over_the_system_default() {
        let printers = [
            printer("HP LaserJet", true, ""),
            printer("Zebra ZP 450", false, ""),
        ];

        assert_eq!(
            choose_from(None, &printers),
            Some(PrinterChoice {
                name: "Zebra ZP 450".to_string(),
                source: PrinterSource::Automatic,
            })
        );
    }

    #[test]
    fn choose_from_orders_zpl_printers_by_name_ignoring_case() {
        let printers = [
            printer("Zebra ZP 450", false, ""),
            printer("alpha ZPL", true, ""),
        ];

        assert_eq!(
            choose_from(None, &printers),
            Some(PrinterChoice {
                name: "alpha ZPL".to_string(),
                source: PrinterSource::Automatic,
            })
        );
    }

    #[test]
    fn choose_from_takes_an_online_zpl_printer_before_an_offline_one() {
        let printers = [
            Printer {
                offline: true,
                ..printer("ZDesigner ZD420", false, "")
            },
            printer("ZDesigner ZD420 (Copy 1)", false, ""),
        ];

        assert_eq!(
            choose_from(None, &printers),
            Some(PrinterChoice {
                name: "ZDesigner ZD420 (Copy 1)".to_string(),
                source: PrinterSource::Automatic,
            })
        );
    }

    #[test]
    fn choose_from_uses_the_system_default_when_none_look_like_zpl() {
        let printers = [
            printer("Brother HL-L2350DW series Printer", false, ""),
            printer("Microsoft Print to PDF", true, ""),
        ];

        assert_eq!(
            choose_from(None, &printers),
            Some(PrinterChoice {
                name: "Microsoft Print to PDF".to_string(),
                source: PrinterSource::Automatic,
            })
        );
    }

    #[test]
    fn choose_from_uses_the_first_printer_when_none_is_the_default() {
        let printers = [
            printer("Brother HL-L2350DW series Printer", false, ""),
            printer("Microsoft Print to PDF", false, ""),
        ];

        assert_eq!(
            choose_from(None, &printers),
            Some(PrinterChoice {
                name: "Brother HL-L2350DW series Printer".to_string(),
                source: PrinterSource::Automatic,
            })
        );
    }

    #[test]
    fn choose_from_returns_none_when_no_printer_is_installed() {
        assert_eq!(choose_from(None, &[]), None);
    }
}
