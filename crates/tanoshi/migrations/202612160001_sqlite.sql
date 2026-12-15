-- Category names used to be unique across all users. SQLite can't drop a UNIQUE
-- constraint, so rebuild the table. Copy and drop the links to it first, since
-- dropping it would delete them.
CREATE TABLE user_category_new (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL,
    name VARCHAR(255) NOT NULL,
    UNIQUE(user_id, name),
    FOREIGN KEY (user_id) REFERENCES user(id) ON DELETE CASCADE
);

INSERT INTO user_category_new(id, user_id, name)
SELECT c.id, c.user_id, c.name FROM user_category c JOIN user ON user.id = c.user_id;

CREATE TABLE library_category_new (
    library_id INTEGER NOT NULL,
    category_id INTEGER NOT NULL,
    PRIMARY KEY(library_id, category_id),
    FOREIGN KEY (library_id) REFERENCES user_library(id) ON DELETE CASCADE,
    FOREIGN KEY (category_id) REFERENCES user_category_new(id) ON DELETE CASCADE
);

-- Leave out links to another user's category. They hid the manga from the
-- library; without one it is in the default category.
INSERT INTO library_category_new(library_id, category_id)
SELECT lc.library_id, lc.category_id
FROM library_category lc
    JOIN user_library l ON l.id = lc.library_id
    JOIN user_category_new c ON c.id = lc.category_id AND c.user_id = l.user_id;

DROP TABLE library_category;
DROP TABLE user_category;
-- This also updates the reference in library_category_new.
ALTER TABLE user_category_new RENAME TO user_category;
ALTER TABLE library_category_new RENAME TO library_category;
