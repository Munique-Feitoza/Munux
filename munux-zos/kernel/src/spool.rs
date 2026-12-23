//! Área de Spool do JES (Fase 3).
//!
//! Modela datasets de spool (`SYSIN` e `SYSOUT`) orientados a registro de até
//! 80 bytes (referência histórica aos cartões/linhas de 80 colunas), com
//! alocação estática sem heap (`no_std`) e reader/writer por handle.

const MAX_SPOOL_DATASETS: usize = 32;
const MAX_RECORDS_PER_DS: usize = 8;
const MAX_RECORD_LEN: usize = 80;

/// Tipo de dataset de spool associado a um job.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SpoolKind {
    Sysin,
    Sysout,
}

/// Registro individual de até 80 bytes dentro de um dataset de spool.
#[derive(Clone, Copy)]
struct SpoolRecord {
    len: usize,
    data: [u8; MAX_RECORD_LEN],
}

impl SpoolRecord {
    const fn empty() -> Self {
        Self {
            len: 0,
            data: [0; MAX_RECORD_LEN],
        }
    }
}

/// Um dataset de spool (`SYSIN` ou `SYSOUT`) pertencente a um job (`JOBnnnnn`).
#[derive(Clone, Copy)]
struct SpoolDataset {
    in_use: bool,
    job_id: u32,
    ddname: [u8; 8],
    kind: SpoolKind,
    count: usize,
    records: [SpoolRecord; MAX_RECORDS_PER_DS],
}

impl SpoolDataset {
    const fn empty() -> Self {
        Self {
            in_use: false,
            job_id: 0,
            ddname: [b' '; 8],
            kind: SpoolKind::Sysout,
            count: 0,
            records: [SpoolRecord::empty(); MAX_RECORDS_PER_DS],
        }
    }
}

/// Pool estático de datasets de spool do JES.
pub struct Spool {
    datasets: [SpoolDataset; MAX_SPOOL_DATASETS],
}

impl Spool {
    pub const fn new() -> Self {
        Self {
            datasets: [SpoolDataset::empty(); MAX_SPOOL_DATASETS],
        }
    }

    /// Aloca um dataset de spool para `job_id` e devolve o handle (índice).
    pub fn alloc(&mut self, job_id: u32, ddname: &[u8; 8], kind: SpoolKind) -> Option<usize> {
        for (idx, ds) in self.datasets.iter_mut().enumerate() {
            if !ds.in_use {
                ds.in_use = true;
                ds.job_id = job_id;
                ds.ddname = *ddname;
                ds.kind = kind;
                ds.count = 0;
                return Some(idx);
            }
        }
        None
    }

    /// Writer de spool: grava um registro (truncado a 80 bytes) no dataset.
    pub fn write_record(&mut self, handle: usize, line: &[u8]) -> bool {
        let Some(ds) = self.datasets.get_mut(handle) else {
            return false;
        };
        if !ds.in_use || ds.count >= MAX_RECORDS_PER_DS {
            return false;
        }
        let rec = &mut ds.records[ds.count];
        let copy_len = line.len().min(MAX_RECORD_LEN);
        rec.data[..copy_len].copy_from_slice(&line[..copy_len]);
        rec.len = copy_len;
        ds.count += 1;
        true
    }

    /// Reader de spool: lê o registro `rec_idx` do dataset.
    pub fn read_record(&self, handle: usize, rec_idx: usize) -> Option<&[u8]> {
        let ds = self.datasets.get(handle)?;
        if !ds.in_use || rec_idx >= ds.count {
            return None;
        }
        let rec = &ds.records[rec_idx];
        Some(&rec.data[..rec.len])
    }

    /// Quantidade de registros gravados no dataset.
    pub fn record_count(&self, handle: usize) -> usize {
        self.datasets
            .get(handle)
            .filter(|ds| ds.in_use)
            .map_or(0, |ds| ds.count)
    }

    /// Nome DD (8 bytes) do dataset de spool.
    pub fn ddname(&self, handle: usize) -> Option<&[u8; 8]> {
        self.datasets
            .get(handle)
            .filter(|ds| ds.in_use)
            .map(|ds| &ds.ddname)
    }

    /// Libera todos os datasets de spool de um job na fase PURGE.
    pub fn purge_job(&mut self, job_id: u32) -> usize {
        let mut freed = 0;
        for ds in &mut self.datasets {
            if ds.in_use && ds.job_id == job_id {
                *ds = SpoolDataset::empty();
                freed += 1;
            }
        }
        freed
    }

    /// Quantidade de datasets em uso no spool.
    pub fn used_slots(&self) -> usize {
        self.datasets.iter().filter(|ds| ds.in_use).count()
    }

    /// Capacidade total de datasets no spool.
    pub const fn total_slots(&self) -> usize {
        MAX_SPOOL_DATASETS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alloc_write_read_and_purge_cycle() {
        let mut spool = Spool::new();
        assert_eq!(spool.used_slots(), 0);

        let h_in = spool.alloc(1, b"SYSIN   ", SpoolKind::Sysin).unwrap();
        let h_out = spool.alloc(1, b"SYSOUT  ", SpoolKind::Sysout).unwrap();
        assert_eq!(spool.used_slots(), 2);

        assert!(spool.write_record(h_in, b"SORT FIELDS=(1,8,CH,A)"));
        assert!(spool.write_record(h_out, b"STEP 1/1 RC=0000"));
        assert_eq!(spool.record_count(h_in), 1);
        assert_eq!(
            spool.read_record(h_in, 0),
            Some(&b"SORT FIELDS=(1,8,CH,A)"[..])
        );
        assert_eq!(spool.read_record(h_out, 0), Some(&b"STEP 1/1 RC=0000"[..]));
        assert_eq!(spool.ddname(h_out), Some(b"SYSOUT  "));

        assert_eq!(spool.purge_job(1), 2);
        assert_eq!(spool.used_slots(), 0);
        assert_eq!(spool.read_record(h_in, 0), None);
    }

    #[test]
    fn truncates_long_records_and_enforces_max_records() {
        let mut spool = Spool::new();
        let h = spool.alloc(2, b"SYSOUT  ", SpoolKind::Sysout).unwrap();

        let long_line = [b'X'; 120];
        assert!(spool.write_record(h, &long_line));
        assert_eq!(spool.read_record(h, 0).unwrap().len(), MAX_RECORD_LEN);

        for _ in 1..MAX_RECORDS_PER_DS {
            assert!(spool.write_record(h, b"OK"));
        }
        assert!(!spool.write_record(h, b"OVERFLOW"));
    }
}
