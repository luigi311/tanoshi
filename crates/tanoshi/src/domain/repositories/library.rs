use std::collections::{HashMap, HashSet};

use async_trait::async_trait;

use futures::stream::BoxStream;
use thiserror::Error;

use crate::domain::entities::{
    library::{Category, LibraryUpdate, MangaMigration},
    manga::Manga,
    user::User,
};

#[derive(Debug, Error)]
pub enum LibraryRepositoryError {
    #[error("database error: {0}")]
    DbError(#[from] sqlx::Error),
    #[error("the destination manga has no chapters")]
    EmptyDestination,
    #[error("category not found")]
    CategoryNotFound,
}

#[async_trait]
pub trait LibraryRepository: Clone + Send + Sync {
    async fn get_categories_by_user_id(
        &self,
        user_id: i64,
    ) -> Result<Vec<Category>, LibraryRepositoryError>;

    async fn get_category_by_id(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<Category, LibraryRepositoryError>;

    async fn create_category(
        &self,
        user_id: i64,
        name: &str,
    ) -> Result<Category, LibraryRepositoryError>;

    async fn rename_category(
        &self,
        user_id: i64,
        id: i64,
        name: &str,
    ) -> Result<Category, LibraryRepositoryError>;

    async fn delete_category(&self, user_id: i64, id: i64) -> Result<(), LibraryRepositoryError>;

    async fn get_category_count(
        &self,
        user_id: i64,
    ) -> Result<HashMap<Option<i64>, i64>, LibraryRepositoryError>;

    async fn get_users_by_manga_id(
        &self,
        manga_id: i64,
    ) -> Result<Vec<User>, LibraryRepositoryError>;

    fn get_manga_from_all_users_library_stream(
        &self,
    ) -> BoxStream<'_, Result<Manga, LibraryRepositoryError>>;

    fn get_manga_from_all_users_library_by_manga_id_stream(
        &self,
        id: i64,
    ) -> BoxStream<'_, Result<Manga, LibraryRepositoryError>>;

    fn get_manga_from_user_library_stream(
        &self,
        user_id: i64,
    ) -> BoxStream<'_, Result<Manga, LibraryRepositoryError>>;

    async fn get_manga_from_library_by_category_id(
        &self,
        user_id: i64,
        category_id: Option<i64>,
    ) -> Result<Vec<Manga>, LibraryRepositoryError>;

    async fn get_favorite_manga_ids(
        &self,
        user_id: i64,
        manga_ids: &[i64],
    ) -> Result<HashSet<i64>, LibraryRepositoryError>;

    async fn get_favorite_manga_paths(
        &self,
        user_id: i64,
        source_id: i64,
        paths: &[String],
    ) -> Result<HashSet<String>, LibraryRepositoryError>;

    /// Changes nothing if a category isn't the user's.
    async fn insert_manga_to_library(
        &self,
        user_id: i64,
        manga_id: i64,
        category_ids: &[i64],
    ) -> Result<(), LibraryRepositoryError>;

    async fn delete_manga_from_library(
        &self,
        user_id: i64,
        manga_id: i64,
    ) -> Result<(), LibraryRepositoryError>;

    /// Replaces a manga in the user's library with another one, moving its
    /// categories and trackers and copying read progress to matching chapters.
    /// The old manga leaves the library but keeps its reading history. If both
    /// are in the library, the destination gains the old manga's categories.
    /// Changes nothing if the destination has no chapters to read.
    async fn migrate_manga(
        &self,
        user_id: i64,
        from_manga_id: i64,
        to_manga_id: i64,
    ) -> Result<MangaMigration, LibraryRepositoryError>;

    async fn get_first_library_updates(
        &self,
        user_id: i64,
        after_timestamp: i64,
        after_id: i64,
        before_timestamp: i64,
        before_id: i64,
        first: i32,
    ) -> Result<Vec<LibraryUpdate>, LibraryRepositoryError>;

    async fn get_last_library_updates(
        &self,
        user_id: i64,
        after_timestamp: i64,
        after_id: i64,
        before_timestamp: i64,
        before_id: i64,
        last: i32,
    ) -> Result<Vec<LibraryUpdate>, LibraryRepositoryError>;

    async fn get_library_updates(
        &self,
        user_id: i64,
        after_timestamp: i64,
        after_id: i64,
        before_timestamp: i64,
        before_id: i64,
    ) -> Result<Vec<LibraryUpdate>, LibraryRepositoryError>;
}
