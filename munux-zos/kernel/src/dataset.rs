//! Fase 5 — Datasets (PS / PDS) e catálogo hierárquico DSN em `#![no_std]`.
//!
//! Armazenamento orientado a registros (80 bytes, estilo mainframe) sobre
//! pools estáticos na memória do kernel, sem alocação dinâmica.

pub const MAX_DSN_LEN: usize = 44;
pub const MAX_DATASETS: usize = 16;
pub const MAX_RECORDS: usize = 8;
pub const MAX_RECORD_LEN: usize = 80;
pub const MAX_MEMBERS: usize = 6;

/// Organização do dataset.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DsOrg {
    Ps,
    Pds,
}

#[derive(Clone, Copy)]
struct Record {
    data: [u8; MAX_RECORD_LEN],
    len: usize,
}

impl Record {
    const fn empty() -> Self {
        Self {
            data: [0; MAX_RECORD_LEN],
            len: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct PdsMember {
    in_use: bool,
    name: [u8; 8],
    records: [Record; MAX_RECORDS],
    count: usize,
}

impl PdsMember {
    const fn empty() -> Self {
        Self {
            in_use: false,
            name: [b' '; 8],
            records: [Record::empty(); MAX_RECORDS],
            count: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct DatasetSlot {
    in_use: bool,
    dsn: [u8; MAX_DSN_LEN],
    dsn_len: usize,
    volser: [u8; 6],
    dsorg: DsOrg,
    ps_records: [Record; MAX_RECORDS],
    ps_count: usize,
    members: [PdsMember; MAX_MEMBERS],
}

impl DatasetSlot {
    const fn empty() -> Self {
        Self {
            in_use: false,
            dsn: [0; MAX_DSN_LEN],
            dsn_len: 0,
            volser: *b"MUNX01",
            dsorg: DsOrg::Ps,
            ps_records: [Record::empty(); MAX_RECORDS],
            ps_count: 0,
            members: [PdsMember::empty(); MAX_MEMBERS],
        }
    }
}

/// Metadados retornados pelo catálogo para um DSN localizado.
#[derive(Clone, Copy)]
pub struct CatalogEntry {
    pub handle: usize,
    pub volser: [u8; 6],
    pub dsorg: DsOrg,
    pub record_count: usize,
}

/// Catálogo DSN + storage físico em memória estática.
pub struct Catalog {
    slots: [DatasetSlot; MAX_DATASETS],
}

fn pad8(src: &[u8]) -> [u8; 8] {
    let mut out = [b' '; 8];
    let n = src.len().min(8);
    out[..n].copy_from_slice(&src[..n]);
    out
}

fn is_dsn_char(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'@' || b == b'#' || b == b'$'
}

/// Valida regras básicas de DSN z/OS:
/// 1..=44 bytes, qualificadores de 1..=8 bytes separados por `.`,
/// primeiro caractere de cada qualificador não numérico.
pub fn validate_dsn(dsn: &[u8]) -> bool {
    if dsn.is_empty() || dsn.len() > MAX_DSN_LEN {
        return false;
    }
    for qual in dsn.split(|&b| b == b'.') {
        if qual.is_empty() || qual.len() > 8 {
            return false;
        }
        let first = qual[0];
        if first.is_ascii_digit() || !is_dsn_char(first) {
            return false;
        }
        if !qual.iter().copied().all(is_dsn_char) {
            return false;
        }
    }
    true
}

impl Catalog {
    pub const fn new() -> Self {
        Self {
            slots: [DatasetSlot::empty(); MAX_DATASETS],
        }
    }

    /// Aloca e cataloga um dataset PS ou PDS. Retorna `None` se inválido, duplicado ou cheio.
    pub fn alloc(&mut self, dsn: &[u8], volser: &[u8; 6], dsorg: DsOrg) -> Option<usize> {
        if !validate_dsn(dsn) || self.locate(dsn).is_some() {
            return None;
        }
        for (idx, slot) in self.slots.iter_mut().enumerate() {
            if !slot.in_use {
                *slot = DatasetSlot::empty();
                slot.in_use = true;
                slot.dsn[..dsn.len()].copy_from_slice(dsn);
                slot.dsn_len = dsn.len();
                slot.volser = *volser;
                slot.dsorg = dsorg;
                return Some(idx);
            }
        }
        None
    }

    /// Consulta um DSN no catálogo.
    pub fn locate(&self, dsn: &[u8]) -> Option<CatalogEntry> {
        for (idx, slot) in self.slots.iter().enumerate() {
            if slot.in_use && slot.dsn_len == dsn.len() && &slot.dsn[..slot.dsn_len] == dsn {
                let record_count = match slot.dsorg {
                    DsOrg::Ps => slot.ps_count,
                    DsOrg::Pds => slot.members.iter().filter(|m| m.in_use).count(),
                };
                return Some(CatalogEntry {
                    handle: idx,
                    volser: slot.volser,
                    dsorg: slot.dsorg,
                    record_count,
                });
            }
        }
        None
    }

    /// Remove um dataset do catálogo e libera o slot físico.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn delete(&mut self, dsn: &[u8]) -> bool {
        if let Some(entry) = self.locate(dsn) {
            self.slots[entry.handle] = DatasetSlot::empty();
            return true;
        }
        false
    }

    /// Grava um registro (até 80 bytes) em um dataset PS.
    pub fn write_ps(&mut self, handle: usize, line: &[u8]) -> bool {
        let Some(slot) = self.slots.get_mut(handle) else {
            return false;
        };
        if !slot.in_use || slot.dsorg != DsOrg::Ps || slot.ps_count >= MAX_RECORDS {
            return false;
        }
        let rec = &mut slot.ps_records[slot.ps_count];
        let copy_len = line.len().min(MAX_RECORD_LEN);
        rec.data[..copy_len].copy_from_slice(&line[..copy_len]);
        rec.len = copy_len;
        slot.ps_count += 1;
        true
    }

    /// Lê um registro de um dataset PS.
    pub fn read_ps(&self, handle: usize, rec_idx: usize) -> Option<&[u8]> {
        let slot = self.slots.get(handle)?;
        if !slot.in_use || slot.dsorg != DsOrg::Ps || rec_idx >= slot.ps_count {
            return None;
        }
        let rec = &slot.ps_records[rec_idx];
        Some(&rec.data[..rec.len])
    }

    /// Grava um registro em um *member* de PDS (criando o member no diretório se necessário).
    pub fn write_pds_member(&mut self, handle: usize, member: &[u8], line: &[u8]) -> bool {
        let Some(slot) = self.slots.get_mut(handle) else {
            return false;
        };
        if !slot.in_use || slot.dsorg != DsOrg::Pds || member.is_empty() || member.len() > 8 {
            return false;
        }
        let mname = pad8(member);
        let mut target_idx = slot
            .members
            .iter()
            .position(|m| m.in_use && m.name == mname);
        if target_idx.is_none() {
            target_idx = slot.members.iter().position(|m| !m.in_use);
            if let Some(idx) = target_idx {
                slot.members[idx] = PdsMember::empty();
                slot.members[idx].in_use = true;
                slot.members[idx].name = mname;
            }
        }
        let Some(idx) = target_idx else {
            return false;
        };
        let m = &mut slot.members[idx];
        if m.count >= MAX_RECORDS {
            return false;
        }
        let rec = &mut m.records[m.count];
        let copy_len = line.len().min(MAX_RECORD_LEN);
        rec.data[..copy_len].copy_from_slice(&line[..copy_len]);
        rec.len = copy_len;
        m.count += 1;
        true
    }

    /// Lê um registro de um *member* de PDS.
    pub fn read_pds_member(&self, handle: usize, member: &[u8], rec_idx: usize) -> Option<&[u8]> {
        let slot = self.slots.get(handle)?;
        if !slot.in_use || slot.dsorg != DsOrg::Pds || member.is_empty() || member.len() > 8 {
            return None;
        }
        let mname = pad8(member);
        let m = slot.members.iter().find(|m| m.in_use && m.name == mname)?;
        if rec_idx >= m.count {
            return None;
        }
        let rec = &m.records[rec_idx];
        Some(&rec.data[..rec.len])
    }

    pub fn used(&self) -> usize {
        self.slots.iter().filter(|s| s.in_use).count()
    }

    pub const fn capacity(&self) -> usize {
        MAX_DATASETS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsn_validation_rules() {
        assert!(validate_dsn(b"MUNUX.PAYROLL.DATA"));
        assert!(validate_dsn(b"SYS1.PROCLIB"));
        assert!(!validate_dsn(b""));
        assert!(!validate_dsn(b"MUNUX..DATA"));
        assert!(!validate_dsn(b"MUNUX.123ABC.DATA"));
        assert!(!validate_dsn(b"MUNUX.TOOLONGQUAL.DATA"));
        assert!(!validate_dsn(&[b'A'; 45]));
    }

    #[test]
    fn ps_alloc_write_read_delete() {
        let mut cat = Catalog::new();
        let h = cat
            .alloc(b"MUNUX.PAYROLL.DATA", b"MUNX01", DsOrg::Ps)
            .expect("aloca PS");
        assert!(cat
            .alloc(b"MUNUX.PAYROLL.DATA", b"MUNX01", DsOrg::Ps)
            .is_none());

        assert!(cat.write_ps(h, b"EMP001 MUNIQUE 5000"));
        assert!(cat.write_ps(h, b"EMP002 CARLOS  4200"));
        assert_eq!(cat.read_ps(h, 0), Some(&b"EMP001 MUNIQUE 5000"[..]));
        assert_eq!(cat.read_ps(h, 1), Some(&b"EMP002 CARLOS  4200"[..]));
        assert_eq!(cat.read_ps(h, 2), None);

        let entry = cat.locate(b"MUNUX.PAYROLL.DATA").unwrap();
        assert_eq!(entry.dsorg, DsOrg::Ps);
        assert_eq!(&entry.volser, b"MUNX01");
        assert_eq!(entry.record_count, 2);

        assert!(cat.delete(b"MUNUX.PAYROLL.DATA"));
        assert!(cat.locate(b"MUNUX.PAYROLL.DATA").is_none());
        assert_eq!(cat.used(), 0);
    }

    #[test]
    fn pds_directory_and_members() {
        let mut cat = Catalog::new();
        let h = cat
            .alloc(b"MUNUX.PROCLIB", b"SYS001", DsOrg::Pds)
            .expect("aloca PDS");

        assert!(cat.write_pds_member(h, b"PAYPROC", b"//PAYPROC PROC"));
        assert!(cat.write_pds_member(h, b"PAYPROC", b"//STEP1   EXEC PGM=PAYCALC"));
        assert!(cat.write_pds_member(h, b"BKUPPROC", b"//BKUP    EXEC PGM=ADRDSSU"));

        assert_eq!(
            cat.read_pds_member(h, b"PAYPROC", 1),
            Some(&b"//STEP1   EXEC PGM=PAYCALC"[..])
        );
        assert_eq!(
            cat.read_pds_member(h, b"BKUPPROC", 0),
            Some(&b"//BKUP    EXEC PGM=ADRDSSU"[..])
        );
        assert_eq!(cat.read_pds_member(h, b"MISSING", 0), None);

        let entry = cat.locate(b"MUNUX.PROCLIB").unwrap();
        assert_eq!(entry.dsorg, DsOrg::Pds);
        assert_eq!(entry.record_count, 2);
    }
}
