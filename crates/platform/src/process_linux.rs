//! Hilos de trabajo del sistema.

/// Prioridad del hilo actual. En Linux se acepta por compatibilidad con la API
/// de macOS; el planificador la ignora.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadQos {
    UserInteractive,
    UserInitiated,
    Utility,
}

/// Linux no expone `pthread_set_qos_class_self_np`: no hay nada que fijar.
pub fn set_thread_qos(_qos: ThreadQos) -> bool {
    false
}

/// Ejecuta `work` en un hilo propio con nombre. Si no se puede crear el hilo,
/// se ejecuta en el llamador para no perder el trabajo.
pub fn spawn_detached(name: &str, work: impl FnOnce() + Send + 'static) {
    let clean: String = name.chars().filter(|&c| c != '\0').collect();
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(work)));
    let inner = slot.clone();
    let spawned = std::thread::Builder::new().name(clean).spawn(move || {
        let work = inner.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(work) = work {
            work();
        }
    });
    if let Err(error) = spawned {
        log::error!("No se pudo crear el hilo {name}: {error}; se ejecuta en el llamador");
        let work = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(work) = work {
            work();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn detached_work_runs_in_another_thread() {
        let (tx, rx) = mpsc::channel();
        spawn_detached("prueba", move || {
            tx.send(std::thread::current().name().map(str::to_owned)).unwrap();
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap().as_deref(), Some("prueba"));
    }

    #[test]
    fn qos_is_accepted_without_panic() {
        for qos in [ThreadQos::UserInteractive, ThreadQos::UserInitiated, ThreadQos::Utility] {
            let _ = set_thread_qos(qos);
        }
    }
}
