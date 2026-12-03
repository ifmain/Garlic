#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Disconnect,
    Wait,
    Connect,
    SignIn,
}

pub(super) fn action(running: bool, restoring: bool, authorized: bool) -> Action {
    if running {
        Action::Disconnect
    } else if restoring {
        Action::Wait
    } else if authorized {
        Action::Connect
    } else {
        Action::SignIn
    }
}

impl Action {
    pub(super) fn button(self) -> (&'static str, bool) {
        match self {
            Self::Disconnect => ("Отключить", true),
            Self::Wait => ("Подождите…", false),
            Self::Connect => ("Подключиться", true),
            Self::SignIn => ("Настроить вход", true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_waits_for_the_result() {
        assert_eq!(action(false, true, false).button(), ("Подождите…", false));
        assert_eq!(action(false, false, true).button(), ("Подключиться", true));
        assert_eq!(action(false, false, false).button(), ("Настроить вход", true));
    }

    #[test]
    fn an_existing_tunnel_can_be_disconnected_during_restore() {
        assert_eq!(action(true, true, false).button(), ("Отключить", true));
    }
}
