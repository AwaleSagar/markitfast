//! Python bindings. The Python package in `python/markitfast` wraps these
//! to match MarkItDown's interface (`MarkItDown().convert(...)`).

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyBytes;

use markitfast_core::{MarkItFast, StreamInfo};

#[pyclass(name = "DocumentConverterResult", frozen)]
struct PyResult_ {
    #[pyo3(get)]
    markdown: String,
    #[pyo3(get)]
    title: Option<String>,
}

#[pymethods]
impl PyResult_ {
    /// MarkItDown's older name for `markdown`.
    #[getter]
    fn text_content(&self) -> &str {
        &self.markdown
    }

    fn __str__(&self) -> &str {
        &self.markdown
    }
}

fn wrap(
    r: markitfast_core::Result<markitfast_core::DocumentConverterResult>,
) -> PyResult<PyResult_> {
    let r = r.map_err(|e| PyValueError::new_err(e.to_string()))?;
    Ok(PyResult_ {
        markdown: r.markdown,
        title: r.title,
    })
}

/// Convert a local file. The GIL is released while converting.
#[pyfunction]
fn convert_local(py: Python<'_>, path: String) -> PyResult<PyResult_> {
    wrap(py.allow_threads(|| MarkItFast::new().convert_file(path)))
}

/// Convert bytes, with an optional extension hint such as ".csv".
#[pyfunction]
#[pyo3(signature = (data, file_extension=None))]
fn convert_bytes(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    file_extension: Option<String>,
) -> PyResult<PyResult_> {
    let info = file_extension
        .as_deref()
        .map(StreamInfo::with_extension)
        .unwrap_or_default();
    // Python bytes are immutable and the bound reference lives through allow_threads.
    // Snapshot other inputs before releasing the GIL, as they may be mutable.
    let owned;
    let bytes = if let Ok(buffer) = data.downcast::<PyBytes>() {
        buffer.as_bytes()
    } else {
        owned = data.extract::<Vec<u8>>()?;
        owned.as_slice()
    };
    wrap(py.allow_threads(|| MarkItFast::new().convert_bytes(bytes, &info)))
}

#[pymodule]
fn _markitfast(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyResult_>()?;
    m.add_function(wrap_pyfunction!(convert_local, m)?)?;
    m.add_function(wrap_pyfunction!(convert_bytes, m)?)?;
    Ok(())
}
