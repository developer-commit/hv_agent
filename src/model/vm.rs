#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmSelector {
    Default,
    Named(String),
}

impl TryFrom<Option<String>> for VmSelector {
    type Error = &'static str;

    fn try_from(name: Option<String>) -> Result<Self, Self::Error> {
        match name {
            None => Ok(Self::Default),
            Some(name) => {
                let name = name.trim();
                if name.is_empty() {
                    Err("VM name cannot be empty")
                } else {
                    Ok(Self::Named(name.to_owned()))
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedVm {
    pub name: String,
    pub id: String,
}

impl ResolvedVm {
    pub fn new(name: impl Into<String>, id: impl Into<String>) -> Result<Self, &'static str> {
        let name = name.into();
        let id = id.into();

        if name.trim().is_empty() {
            return Err("VM name cannot be empty");
        }
        if id.trim().is_empty() {
            return Err("VM ID cannot be empty");
        }

        Ok(Self { name, id })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_explicit_vm_name() {
        let selector = VmSelector::try_from(Some("  TestVM  ".to_owned())).unwrap();
        assert_eq!(selector, VmSelector::Named("TestVM".to_owned()));
    }

    #[test]
    fn rejects_empty_vm_name() {
        assert!(VmSelector::try_from(Some("   ".to_owned())).is_err());
    }
}
