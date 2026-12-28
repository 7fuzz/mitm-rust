use std::collections::HashMap;

#[derive(Default)]
pub struct TestStorage(HashMap<String, String>);

pub fn with(key: &str, value: &str) -> TestStorage {
    TestStorage(HashMap::from([(key.to_string(), value.to_string())]))
}

impl eframe::Storage for TestStorage {
    fn get_string(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }

    fn set_string(&mut self, key: &str, value: String) {
        self.0.insert(key.to_string(), value);
    }

    fn remove_string(&mut self, key: &str) {
        self.0.remove(key);
    }

    fn flush(&mut self) {}
}
