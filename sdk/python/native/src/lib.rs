//! Python glue. `PyO3` generates unsafe `CPython` ABI shims around safe Rust pricing code.

#[pyo3::pymodule]
mod _native {
    use pyo3::{exceptions::PyValueError, prelude::*};

    fn py_error(error: &pricelab_offline::Error) -> PyErr {
        PyValueError::new_err(error.to_string())
    }

    #[pyfunction]
    fn price_contract(input: &str) -> PyResult<String> {
        pricelab_offline::price_contract(input).map_err(|err| py_error(&err))
    }

    #[pyfunction]
    fn price_book(input: &str) -> PyResult<String> {
        pricelab_offline::price_book(input).map_err(|err| py_error(&err))
    }

    #[pyfunction]
    fn customer_margin(input: &str) -> PyResult<String> {
        pricelab_offline::customer_margin(input).map_err(|err| py_error(&err))
    }

    #[pyfunction]
    fn quote_price(input: &str) -> PyResult<String> {
        pricelab_offline::quote_price(input).map_err(|err| py_error(&err))
    }

    #[pyfunction]
    fn validate_audr(input: &str) -> PyResult<String> {
        pricelab_offline::validate_audr(input).map_err(|err| py_error(&err))
    }
}
