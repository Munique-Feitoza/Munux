//! Fase 4 — Parser de JCL (Job Control Language) em `#![no_std]`.
//!
//! Suporta os statements essenciais do z/OS em buffers de tamanho fixo:
//! - `//JOBNAME JOB CLASS=A,PRTY=8`
//! - `//STEPNAME EXEC PGM=PROG`
//! - `//DDNAME DD SYSOUT=*` | `DD *` | `DD DUMMY` | `DD DSN=...,DISP=...`
//! - Comentários `//*` e delimitador `/*`.

pub const MAX_STEPS: usize = 4;
pub const MAX_DDS_PER_STEP: usize = 4;
pub const MAX_DSN_LEN: usize = 44;

/// Destino de uma alocação DD (Data Definition).
#[derive(Clone, Copy)]
pub enum DdTarget {
    Sysout(u8),
    Sysin,
    Dummy,
    Dsn { name: [u8; MAX_DSN_LEN], len: usize },
}

/// Uma alocação DD vinculada a um step.
#[derive(Clone, Copy)]
pub struct DdAlloc {
    pub ddname: [u8; 8],
    pub target: DdTarget,
}

/// Um step `EXEC PGM=...` com seus DDs alocados e código de retorno.
#[derive(Clone, Copy)]
pub struct ExecStep {
    pub stepname: [u8; 8],
    pub pgm: [u8; 8],
    pub dds: [Option<DdAlloc>; MAX_DDS_PER_STEP],
    pub dd_count: usize,
    pub rc: u16,
}

/// Job JCL já parseado e pronto para submissão ao JES.
pub struct ParsedJob {
    pub jobname: [u8; 8],
    pub class: u8,
    pub prty: u8,
    pub steps: [Option<ExecStep>; MAX_STEPS],
    pub step_count: usize,
}

#[derive(Clone, Copy, Debug)]
pub enum JclError {
    MissingJobCard,
    TooManySteps,
    TooManyDds,
    InvalidStatement,
}

/// Copia até 8 bytes completando com espaços à direita (estilo mainframe).
fn pad8(src: &[u8]) -> [u8; 8] {
    let mut out = [b' '; 8];
    let n = src.len().min(8);
    out[..n].copy_from_slice(&src[..n]);
    out
}

fn trim_ws(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if b == b' ' || b == b'\t' || b == b'\r' {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if b == b' ' || b == b'\t' || b == b'\r' {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

/// Divide a primeira palavra separada por espaços/tabs e o restante da linha.
fn split_word(s: &[u8]) -> (&[u8], &[u8]) {
    let s = trim_ws(s);
    for (i, &b) in s.iter().enumerate() {
        if b == b' ' || b == b'\t' {
            return (&s[..i], trim_ws(&s[i + 1..]));
        }
    }
    (s, b"")
}

/// Procura `key=` em parâmetros separados por vírgula e devolve o valor até a vírgula/fim.
fn find_param<'a>(params: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let mut rest = params;
    while !rest.is_empty() {
        let (part, next) = match rest.iter().position(|&b| b == b',') {
            Some(pos) => (&rest[..pos], &rest[pos + 1..]),
            None => (rest, &[][..]),
        };
        let part = trim_ws(part);
        if part.len() >= key.len() && &part[..key.len()] == key {
            return Some(trim_ws(&part[key.len()..]));
        }
        rest = next;
    }
    None
}

fn parse_u8_dec(bytes: &[u8]) -> Option<u8> {
    if bytes.is_empty() {
        return None;
    }
    let mut val: u16 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val * 10 + u16::from(b - b'0');
        if val > 255 {
            return None;
        }
    }
    Some(val as u8)
}

fn parse_dd_target(operands: &[u8]) -> Result<DdTarget, JclError> {
    let ops = trim_ws(operands);
    if ops == b"*" {
        return Ok(DdTarget::Sysin);
    }
    if ops == b"DUMMY" {
        return Ok(DdTarget::Dummy);
    }
    if let Some(val) = find_param(ops, b"SYSOUT=") {
        let class = val.first().copied().unwrap_or(b'*');
        return Ok(DdTarget::Sysout(class));
    }
    if let Some(dsn) = find_param(ops, b"DSN=") {
        let mut buf = [0u8; MAX_DSN_LEN];
        let n = dsn.len().min(MAX_DSN_LEN);
        buf[..n].copy_from_slice(&dsn[..n]);
        return Ok(DdTarget::Dsn { name: buf, len: n });
    }
    Err(JclError::InvalidStatement)
}

/// Faz o parse de um deck JCL completo em `#![no_std]`.
pub fn parse(source: &[u8]) -> Result<ParsedJob, JclError> {
    let mut job: Option<ParsedJob> = None;

    for raw_line in source.split(|&b| b == b'\n') {
        let line = trim_ws(raw_line);
        if line.is_empty() || line.starts_with(b"//*") || line == b"/*" {
            continue;
        }
        if !line.starts_with(b"//") {
            // Dados inline (ex.: corpo de SYSIN) são ignorados pelo parser estrutural.
            continue;
        }

        let after_slashes = &line[2..];
        let (name_field, rest) = split_word(after_slashes);
        let (op, operands) = split_word(rest);

        if op == b"JOB" {
            let class = find_param(operands, b"CLASS=")
                .and_then(|v| v.first().copied())
                .unwrap_or(b'A');
            let prty = find_param(operands, b"PRTY=")
                .and_then(parse_u8_dec)
                .unwrap_or(8)
                .min(15);

            job = Some(ParsedJob {
                jobname: pad8(name_field),
                class,
                prty,
                steps: [None; MAX_STEPS],
                step_count: 0,
            });
        } else if op == b"EXEC" {
            let parsed = job.as_mut().ok_or(JclError::MissingJobCard)?;
            if parsed.step_count >= MAX_STEPS {
                return Err(JclError::TooManySteps);
            }
            let pgm = find_param(operands, b"PGM=").ok_or(JclError::InvalidStatement)?;
            let stepname = if name_field.is_empty() {
                let mut auto = *b"STEP0   ";
                auto[4] = b'1' + (parsed.step_count as u8);
                auto
            } else {
                pad8(name_field)
            };
            parsed.steps[parsed.step_count] = Some(ExecStep {
                stepname,
                pgm: pad8(pgm),
                dds: [None; MAX_DDS_PER_STEP],
                dd_count: 0,
                rc: 0,
            });
            parsed.step_count += 1;
        } else if op == b"DD" {
            let parsed = job.as_mut().ok_or(JclError::MissingJobCard)?;
            if parsed.step_count == 0 {
                return Err(JclError::InvalidStatement);
            }
            let step = parsed.steps[parsed.step_count - 1]
                .as_mut()
                .ok_or(JclError::InvalidStatement)?;
            if step.dd_count >= MAX_DDS_PER_STEP {
                return Err(JclError::TooManyDds);
            }
            let target = parse_dd_target(operands)?;
            step.dds[step.dd_count] = Some(DdAlloc {
                ddname: pad8(name_field),
                target,
            });
            step.dd_count += 1;
        } else if !op.is_empty() {
            return Err(JclError::InvalidStatement);
        }
    }

    job.ok_or(JclError::MissingJobCard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_valid_multistep_jcl() {
        let deck = b"\
//* COMENTARIO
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
        let job = parse(deck).expect("JCL valido");
        assert_eq!(&job.jobname, b"REPORTS ");
        assert_eq!(job.class, b'A');
        assert_eq!(job.prty, 12);
        assert_eq!(job.step_count, 2);

        let s1 = job.steps[0].unwrap();
        assert_eq!(&s1.stepname, b"STEP1   ");
        assert_eq!(&s1.pgm, b"SORT    ");
        assert_eq!(s1.dd_count, 3);
        assert_eq!(&s1.dds[0].unwrap().ddname, b"SORTIN  ");
        match s1.dds[0].unwrap().target {
            DdTarget::Dsn { name, len } => assert_eq!(&name[..len], b"MUNUX.PAYROLL.DATA"),
            _ => panic!("esperava DdTarget::Dsn"),
        }
        assert!(matches!(s1.dds[1].unwrap().target, DdTarget::Sysout(b'*')));
        assert!(matches!(s1.dds[2].unwrap().target, DdTarget::Sysin));

        let s2 = job.steps[1].unwrap();
        assert_eq!(&s2.stepname, b"STEP2   ");
        assert_eq!(&s2.pgm, b"IEFBR14 ");
        assert_eq!(s2.dd_count, 1);
        assert!(matches!(s2.dds[0].unwrap().target, DdTarget::Dummy));
    }

    #[test]
    fn missing_job_card_returns_error() {
        let deck = b"//STEP1 EXEC PGM=IEFBR14\n";
        assert!(matches!(parse(deck), Err(JclError::MissingJobCard)));
    }

    #[test]
    fn invalid_dd_returns_error() {
        let deck = b"//MYJOB JOB CLASS=A\n//S1 EXEC PGM=IEFBR14\n//DD1 DD UNKNOWN=1\n";
        assert!(matches!(parse(deck), Err(JclError::InvalidStatement)));
    }

    #[test]
    fn too_many_steps_returns_error() {
        let deck = b"\
//MYJOB JOB CLASS=A
//S1 EXEC PGM=P1
//S2 EXEC PGM=P2
//S3 EXEC PGM=P3
//S4 EXEC PGM=P4
//S5 EXEC PGM=P5
";
        assert!(matches!(parse(deck), Err(JclError::TooManySteps)));
    }
}
