// Release builds call the original filesystem operations directly. Tests can
// inject a one-shot error on the writer thread without affecting other stores.
macro_rules! disk_op {
    ($site:ident, $operation:expr) => {{
        #[cfg(test)]
        $crate::storage::fault::check($crate::storage::fault::Site::$site)?;
        $operation
    }};
}
macro_rules! disk_write {
    ($site:ident, $file:expr, $bytes:expr) => {{
        #[cfg(test)]
        let result =
            $crate::storage::fault::write($crate::storage::fault::Site::$site, &mut $file, $bytes);
        #[cfg(not(test))]
        let result = ($file).write_all($bytes);
        result
    }};
}

pub(crate) mod chain;
#[cfg(test)]
mod fault;
pub(crate) mod journal;
pub(crate) mod locator;
