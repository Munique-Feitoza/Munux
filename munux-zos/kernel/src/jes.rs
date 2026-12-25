//! JES — Job Entry Subsystem (Fase 2).
//!
//! Modela os conceitos de mainframe do processamento em lote:
//! - **Address spaces:** um espaço de endereçamento por job (aqui como
//!   estrutura + ASID; a isolação por hardware via DAT é hardening futuro).
//! - **Escalonamento batch:** o dispatcher escolhe o job de maior prioridade
//!   na fila INPUT e o roda até o fim — sem preempção interativa.
//! - **Máquina de estados do job:** `INPUT → ACTIVE → OUTPUT → PURGE`.
//!
//! Sem heap: pools de tamanho fixo. Saída pelo console SCLP.

#![allow(clippy::cast_possible_truncation)]

use crate::console_write as w;
use crate::console_write_u32_pad as wpad;
use crate::dataset::{Catalog, DsOrg};
use crate::jcl::{self, DdTarget, ExecStep, MAX_STEPS};
use crate::spool::{Spool, SpoolKind};

const MAX_ASID: usize = 8;
const MAX_JOBS: usize = 16;

/// Estados pelos quais um job passa no seu ciclo de vida.
#[derive(Clone, Copy, PartialEq, Eq)]
enum JobState {
    Input,
    Active,
    Output,
    Purge,
}

/// Um espaço de endereçamento (ASID = Address Space IDentifier).
#[derive(Clone, Copy)]
struct AddressSpace {
    asid: u16,
    in_use: bool,
}

/// Um job em lote.
#[derive(Clone, Copy)]
struct Job {
    id: u32,       // número do job (JOBnnnnn)
    name: [u8; 8], // nome de 8 caracteres (estilo mainframe)
    class: u8,     // classe do job (A-Z)
    priority: u8,  // 0..15 — maior = mais prioritário
    state: JobState,
    asid: u16, // espaço de endereçamento atribuído
    steps: u8, // simulação de trabalho: número de passos
    sysin: Option<usize>,
    sysout: Option<usize>,
    jcl_steps: [Option<ExecStep>; MAX_STEPS],
}

/// O subsistema de entrada de jobs: pool de address spaces, fila, spool e catálogo.
struct Jes {
    spaces: [AddressSpace; MAX_ASID],
    jobs: [Option<Job>; MAX_JOBS],
    spool: Spool,
    catalog: Catalog,
    next_job_no: u32,
}

impl Jes {
    fn new() -> Self {
        let mut spaces = [AddressSpace {
            asid: 0,
            in_use: false,
        }; MAX_ASID];
        for (i, s) in spaces.iter_mut().enumerate() {
            s.asid = i as u16 + 1; // ASIDs 1..=MAX_ASID (0 fica reservado)
        }
        Jes {
            spaces,
            jobs: [None; MAX_JOBS],
            spool: Spool::new(),
            catalog: Catalog::new(),
            next_job_no: 1,
        }
    }

    /// Submete um job (entra na fila INPUT) com registros SYSIN opcionais.
    /// Devolve o número do job, ou 0 se cheio.
    fn submit(
        &mut self,
        name: &[u8; 8],
        class: u8,
        priority: u8,
        steps: u8,
        sysin_lines: &[&[u8]],
    ) -> u32 {
        for slot in &mut self.jobs {
            if slot.is_none() {
                let id = self.next_job_no;
                self.next_job_no += 1;
                let sysin = if sysin_lines.is_empty() {
                    None
                } else {
                    let handle = self.spool.alloc(id, b"SYSIN   ", SpoolKind::Sysin);
                    if let Some(h) = handle {
                        for line in sysin_lines {
                            self.spool.write_record(h, line);
                        }
                    }
                    handle
                };
                *slot = Some(Job {
                    id,
                    name: *name,
                    class,
                    priority,
                    state: JobState::Input,
                    asid: 0,
                    steps,
                    sysin,
                    sysout: None,
                    jcl_steps: [None; MAX_STEPS],
                });
                return id;
            }
        }
        0
    }

    /// Submete um deck JCL completo: faz parse de `//JOB`, `//EXEC`, `//DD`
    /// e captura linhas inline de `DD *` para o spool `SYSIN`.
    fn submit_jcl(&mut self, source: &[u8]) -> u32 {
        let Ok(parsed) = jcl::parse(source) else {
            w(b"[JCL] erro ao interpretar JCL\n");
            return 0;
        };

        for slot in &mut self.jobs {
            if slot.is_none() {
                let id = self.next_job_no;
                self.next_job_no += 1;

                // Coleta linhas inline (não começam com "//" nem "/*") para SYSIN.
                let mut sysin: Option<usize> = None;
                for raw in source.split(|&b| b == b'\n') {
                    let mut line = raw;
                    if let Some(&b'\r') = line.last() {
                        line = &line[..line.len() - 1];
                    }
                    if line.is_empty() || line.starts_with(b"//") || line == b"/*" {
                        continue;
                    }
                    if sysin.is_none() {
                        sysin = self.spool.alloc(id, b"SYSIN   ", SpoolKind::Sysin);
                    }
                    if let Some(h) = sysin {
                        self.spool.write_record(h, line);
                    }
                }

                *slot = Some(Job {
                    id,
                    name: parsed.jobname,
                    class: parsed.class,
                    priority: parsed.prty,
                    state: JobState::Input,
                    asid: 0,
                    steps: parsed.step_count as u8,
                    sysin,
                    sysout: None,
                    jcl_steps: parsed.steps,
                });
                return id;
            }
        }
        0
    }

    /// Aloca o primeiro address space livre. Devolve o ASID, ou 0 se esgotado.
    fn alloc_asid(&mut self) -> u16 {
        for s in &mut self.spaces {
            if !s.in_use {
                s.in_use = true;
                return s.asid;
            }
        }
        0
    }

    fn free_asid(&mut self, asid: u16) {
        for s in &mut self.spaces {
            if s.asid == asid {
                s.in_use = false;
            }
        }
    }

    /// Índice do job INPUT de maior prioridade (batch, sem preempção).
    fn pick_next(&self) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (i, slot) in self.jobs.iter().enumerate() {
            let Some(j) = slot else { continue };
            if j.state != JobState::Input {
                continue;
            }
            match best {
                Some(b) => {
                    if let Some(bj) = &self.jobs[b] {
                        if j.priority > bj.priority {
                            best = Some(i);
                        }
                    }
                }
                None => best = Some(i),
            }
        }
        best
    }

    /// Imprime o prefixo identificando o job: `JOBnnnnn NOME     cl X pri NN`.
    fn print_prefix(job: &Job) {
        w(b"JOB");
        wpad(job.id, 5);
        w(b" ");
        w(&job.name);
        w(b" cl ");
        w(&[job.class]);
        w(b" pri ");
        wpad(u32::from(job.priority), 2);
    }

    /// Roda um job até o fim, passando por todos os estados e usando o spool.
    fn dispatch(&mut self, idx: usize) {
        let asid = self.alloc_asid();
        let (job_id, steps, sysin_handle, jcl_steps) = {
            let job = self.jobs[idx].as_ref().unwrap();
            (job.id, job.steps, job.sysin, job.jcl_steps)
        };
        let sysout_handle = self.spool.alloc(job_id, b"SYSOUT  ", SpoolKind::Sysout);

        // INPUT -> ACTIVE
        {
            let job = self.jobs[idx].as_mut().unwrap();
            job.asid = asid;
            job.state = JobState::Active;
            job.sysout = sysout_handle;
        }

        Self::print_prefix(self.jobs[idx].as_ref().unwrap());
        w(b" asid ");
        wpad(u32::from(asid), 2);
        w(b": INPUT -> ACTIVE\n");

        // Leitura do SYSIN no spool, se houver.
        if let Some(sh) = sysin_handle {
            let count = self.spool.record_count(sh);
            for r in 0..count {
                if let Some(rec) = self.spool.read_record(sh, r) {
                    w(b"    SYSIN  > ");
                    w(rec);
                    w(b"\n");
                }
            }
        }

        // Execução: se veio de JCL, mostra steps/DDs reais; senão, executa passos simples.
        for s in 1..=steps {
            let step_idx = usize::from(s - 1);
            if let Some(step) = jcl_steps.get(step_idx).copied().flatten() {
                w(b"    step ");
                w(&step.stepname);
                w(b" PGM=");
                w(&step.pgm);
                w(b" RC=");
                wpad(u32::from(step.rc), 4);
                w(b"\n");

                for dd in step.dds.iter().take(step.dd_count).flatten() {
                    w(b"      DD ");
                    w(&dd.ddname);
                    w(b" -> ");
                    match dd.target {
                        DdTarget::Sysout(cls) => {
                            w(b"SYSOUT(");
                            w(&[cls]);
                            w(b")");
                        }
                        DdTarget::Sysin => w(b"SYSIN(*)"),
                        DdTarget::Dummy => w(b"DUMMY"),
                        DdTarget::Dsn { name, len } => {
                            w(b"DSN=");
                            let dsn = &name[..len];
                            w(dsn);
                            if let Some(entry) = self.catalog.locate(dsn) {
                                w(b" [VOL=");
                                w(&entry.volser);
                                match entry.dsorg {
                                    DsOrg::Ps => {
                                        w(b" PS ");
                                        wpad(entry.record_count as u32, 1);
                                        w(b" rec]");
                                        if let Some(first) = self.catalog.read_ps(entry.handle, 0) {
                                            w(b"\n        rec[0]: ");
                                            w(first);
                                        }
                                    }
                                    DsOrg::Pds => {
                                        w(b" PDS ");
                                        wpad(entry.record_count as u32, 1);
                                        w(b" mem]");
                                    }
                                }
                            } else {
                                w(b" [NOT CATALOGED]");
                            }
                        }
                    }
                    w(b"\n");
                }
            } else {
                w(b"    step ");
                wpad(u32::from(s), 1);
                w(b"/");
                wpad(u32::from(steps), 1);
                w(b" ...\n");
            }

            if let Some(oh) = sysout_handle {
                let mut line = *b"STEP 0/0 RC=0000";
                line[5] = b'0' + (s % 10);
                line[7] = b'0' + (steps % 10);
                self.spool.write_record(oh, &line);
            }
        }

        // ACTIVE -> OUTPUT (SYSOUT pronto)
        self.jobs[idx].as_mut().unwrap().state = JobState::Output;
        Self::print_prefix(self.jobs[idx].as_ref().unwrap());
        w(b": ACTIVE -> OUTPUT (SYSOUT pronto)\n");

        if let Some(oh) = sysout_handle {
            let dd = self.spool.ddname(oh).unwrap_or(b"SYSOUT  ");
            let count = self.spool.record_count(oh);
            for r in 0..count {
                if let Some(rec) = self.spool.read_record(oh, r) {
                    w(b"    ");
                    w(dd);
                    w(b"< ");
                    w(rec);
                    w(b"\n");
                }
            }
        }

        // OUTPUT -> PURGE (libera o address space, purga o spool, remove o job)
        self.jobs[idx].as_mut().unwrap().state = JobState::Purge;
        let purged = self.spool.purge_job(job_id);
        Self::print_prefix(self.jobs[idx].as_ref().unwrap());
        w(b": OUTPUT -> PURGE (asid ");
        wpad(u32::from(asid), 2);
        w(b" liberado, ");
        wpad(purged as u32, 1);
        w(b" spool ds purged)\n\n");

        self.free_asid(asid);
        self.jobs[idx] = None;
    }

    /// Processa toda a fila, em lote, por ordem de prioridade.
    fn run(&mut self) {
        while let Some(idx) = self.pick_next() {
            self.dispatch(idx);
        }
    }
}

/// Demonstração das Fases 3, 4 e 5: catálogo DSN (PS/PDS), JCL e JES.
pub fn run_demo() {
    let mut jes = Jes::new();

    if let Some(h) = jes
        .catalog
        .alloc(b"MUNUX.PAYROLL.DATA", b"MUNX01", DsOrg::Ps)
    {
        jes.catalog.write_ps(h, b"EMP001 MUNIQUE 5000");
        jes.catalog.write_ps(h, b"EMP002 CARLOS  4200");
    }
    if let Some(h) = jes.catalog.alloc(b"MUNUX.PROCLIB", b"SYS001", DsOrg::Pds) {
        jes.catalog
            .write_pds_member(h, b"PAYPROC", b"//STEP1 EXEC PGM=PAYCALC");
        if let Some(line) = jes.catalog.read_pds_member(h, b"PAYPROC", 0) {
            w(b"\n[CAT] MUNUX.PROCLIB(PAYPROC): ");
            w(line);
        }
    }

    w(b"\n[CAT] ");
    wpad(jes.catalog.used() as u32, 1);
    w(b"/");
    wpad(jes.catalog.capacity() as u32, 2);
    w(b" datasets catalogados (PS/PDS).\n");

    jes.submit(
        b"PAYROLL ",
        b'A',
        9,
        3,
        &[b"PGM=PAYCALC,REGION=4M", b"MONTH=2026-12"],
    );
    jes.submit(b"BACKUP  ", b'B', 3, 2, &[b"PGM=ADRDSSU,DUMP=FULL"]);

    let sample_jcl = b"\
//* JOB DE DEMONSTRACAO FASE 4/5
//REPORTS  JOB CLASS=A,PRTY=12
//STEP1    EXEC PGM=SORT
//SORTIN   DD DSN=MUNUX.PAYROLL.DATA,DISP=SHR
//SORTOUT  DD SYSOUT=*
//SYSIN    DD *
SORT FIELDS=(1,8,CH,A)
/*
//STEP2    EXEC PGM=IEFBR14
//AUDIT    DD DUMMY
";
    jes.submit_jcl(sample_jcl);

    w(b"[JES] 3 jobs submetidos (fila INPUT, spool ");
    wpad(jes.spool.used_slots() as u32, 1);
    w(b"/");
    wpad(jes.spool.total_slots() as u32, 2);
    w(b" ds).\n");
    w(b"[JES] Escalonamento batch por prioridade (maior primeiro):\n\n");
    jes.run();
    w(b"[JES] Spool apos PURGE: ");
    wpad(jes.spool.used_slots() as u32, 1);
    w(b"/");
    wpad(jes.spool.total_slots() as u32, 2);
    w(b" ds em uso.\n");
    w(b"[fase 5] Datasets (PS/PDS) + catalogo DSN + JCL/JES: OK\n");
}
