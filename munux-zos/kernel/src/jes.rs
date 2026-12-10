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
}

/// O subsistema de entrada de jobs: pool de address spaces, fila de jobs e spool.
struct Jes {
    spaces: [AddressSpace; MAX_ASID],
    jobs: [Option<Job>; MAX_JOBS],
    spool: Spool,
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
        let (job_id, steps, sysin_handle) = {
            let job = self.jobs[idx].as_ref().unwrap();
            (job.id, job.steps, job.sysin)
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

        // Execução (simulada): imprime cada passo e grava resultado no SYSOUT.
        for s in 1..=steps {
            w(b"    step ");
            wpad(u32::from(s), 1);
            w(b"/");
            wpad(u32::from(steps), 1);
            w(b" ...\n");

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

/// Demonstração da Fase 3: submete jobs com SYSIN, grava SYSOUT no spool e purga.
pub fn run_demo() {
    let mut jes = Jes::new();
    jes.submit(
        b"PAYROLL ",
        b'A',
        9,
        3,
        &[b"PGM=PAYCALC,REGION=4M", b"MONTH=2026-12"],
    );
    jes.submit(b"BACKUP  ", b'B', 3, 2, &[b"PGM=ADRDSSU,DUMP=FULL"]);
    jes.submit(b"REPORTS ", b'A', 6, 2, &[b"PGM=SORT,FIELDS=(1,8,CH,A)"]);

    w(b"\n[JES] 3 jobs submetidos (fila INPUT, spool ");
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
    w(b"[fase 3] JES + spool (SYSIN/SYSOUT) + ciclo de vida: OK\n");
}
