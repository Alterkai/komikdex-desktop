<?php
/**
 * Titles and chapters the way Themesia's manga themes keep them: a title is a
 * post of the type "manga", and a chapter is an ordinary post that names its
 * title in `ero_seri` and its number in `ero_chapter`, with the pages in the text.
 */

defined( 'ABSPATH' ) || exit;

const KDX_MANGA   = 'manga';
const KDX_SERIES  = 'ero_seri';
const KDX_NUMBER  = 'ero_chapter';
/** On chapters made by this plugin: where their pages are. */
const KDX_FOLDER  = '_kdx_folder';
const KDX_VISIBLE = array( 'publish', 'future', 'draft', 'pending', 'private' );
/** Themesia gives chapters to no group; the app wants one, so the site is it. */
const KDX_GROUP   = 1;

function kdx_group() {
	return array(
		'id'   => KDX_GROUP,
		'slug' => 'situs',
		'name' => kdx_plain( get_bloginfo( 'name' ) ) ?: 'Situs ini',
	);
}

function kdx_supported() {
	return post_type_exists( KDX_MANGA );
}

function kdx_require_theme() {
	if ( ! kdx_supported() ) {
		throw new KDX_Error( 409, 'Tema situs ini tidak punya daftar manga Themesia (MangaReader atau MangaStream), jadi belum didukung.' );
	}
}

/** Titles that have every word of `$search`, the closest ones first. */
function kdx_search_manga( $search, $limit ) {
	global $wpdb;
	kdx_require_theme();
	$words = array_slice( preg_split( '/[^\p{L}\p{N}]+/u', $search, -1, PREG_SPLIT_NO_EMPTY ) ?: array(), 0, 12 );
	$where = '';
	foreach ( $words as $word ) {
		$where .= $wpdb->prepare( ' AND post_title LIKE %s', '%' . $wpdb->esc_like( $word ) . '%' );
	}
	$statuses = "'" . implode( "','", KDX_VISIBLE ) . "'";
	$rows     = $wpdb->get_results(
		$wpdb->prepare(
			"SELECT ID, post_title FROM $wpdb->posts
			WHERE post_type = %s AND post_status IN ($statuses) $where
			ORDER BY post_title = %s DESC, CHAR_LENGTH(post_title), ID LIMIT %d", // phpcs:ignore
			KDX_MANGA,
			$search,
			max( 1, min( 50, $limit ) )
		)
	);
	return array_map(
		function ( $row ) {
			return array(
				'id'                => (string) $row->ID,
				'title'             => kdx_plain( $row->post_title ),
				'alternativeTitles' => array(),
			);
		},
		$rows
	);
}

function kdx_plain( $html ) {
	return trim( html_entity_decode( wp_strip_all_tags( $html ), ENT_QUOTES | ENT_HTML5, 'UTF-8' ) );
}

function kdx_find_manga( $id ) {
	kdx_require_theme();
	$manga = is_string( $id ) && ctype_digit( $id ) ? get_post( (int) $id ) : null;
	if ( ! $manga || KDX_MANGA !== $manga->post_type || ! in_array( $manga->post_status, KDX_VISIBLE, true ) ) {
		throw new KDX_Error( 404, 'Judul ini tidak ada di situs.' );
	}
	return $manga;
}

/** "12", "12,5" and "Chapter 12 END" are 12, 12.5 and 12; null without a number. */
function kdx_number( $text ) {
	return preg_match( '/\d+(?:[.,]\d+)?/', (string) $text, $match ) ? (float) str_replace( ',', '.', $match[0] ) : null;
}

function kdx_number_text( $number ) {
	return rtrim( rtrim( number_format( $number, 2, '.', '' ), '0' ), '.' );
}

/** Also what readers do not see yet, so that nothing is made twice. */
function kdx_chapters( $manga_id ) {
	global $wpdb;
	$statuses = "'" . implode( "','", KDX_VISIBLE ) . "'";
	$rows     = $wpdb->get_col(
		$wpdb->prepare(
			"SELECT DISTINCT number.meta_value FROM $wpdb->postmeta series
			JOIN $wpdb->posts post ON post.ID = series.post_id AND post.post_type = 'post' AND post.post_status IN ($statuses)
			JOIN $wpdb->postmeta number ON number.post_id = post.ID AND number.meta_key = %s
			WHERE series.meta_key = %s AND series.meta_value = %s", // phpcs:ignore
			KDX_NUMBER,
			KDX_SERIES,
			(string) $manga_id
		)
	);
	$numbers = array_filter( array_map( 'kdx_number', $rows ), 'is_float' );
	return array_map(
		function ( $number ) {
			return array(
				'number'  => $number,
				'groupId' => KDX_GROUP,
			);
		},
		array_values( array_unique( $numbers ) )
	);
}

function kdx_newest_chapter( $manga_id = null ) {
	$query = array(
		'post_type'        => 'post',
		'post_status'      => array( 'publish', 'future' ),
		'numberposts'      => 1,
		'meta_key'         => KDX_SERIES, // phpcs:ignore
		'suppress_filters' => true,
	);
	if ( $manga_id ) {
		$query['meta_value'] = (string) $manga_id; // phpcs:ignore
	}
	$found = get_posts( $query );
	return $found ? $found[0] : null;
}

/** As the other chapters of the title have them, or as those of other titles do. */
function kdx_categories( $manga ) {
	$sibling = kdx_newest_chapter( $manga->ID );
	if ( $sibling ) {
		return wp_get_post_categories( $sibling->ID );
	}
	$own = get_term_by( 'name', $manga->post_title, 'category' );
	if ( $own ) {
		return array( $own->term_id );
	}
	$other  = kdx_newest_chapter();
	$series = $other ? get_post( (int) get_post_meta( $other->ID, KDX_SERIES, true ) ) : null;
	if ( $series && has_term( $series->post_title, 'category', $other ) ) {
		$made = wp_insert_term( wp_slash( $manga->post_title ), 'category' );
		return is_wp_error( $made ) ? array() : array( $made['term_id'] );
	}
	return array();
}

function kdx_chapter_title( $manga, $number, $title ) {
	$pattern = get_option( 'kdx_title', '{manga} Chapter {nomor}' );
	$text    = strtr(
		$pattern,
		array(
			'{manga}' => $manga->post_title,
			'{nomor}' => $number,
		)
	);
	return '' === $title ? $text : "$text - $title";
}

/** Status and date for `wp_insert_post`. */
function kdx_release( $body ) {
	$at = kdx_text( $body, 'publishAt' );
	if ( ! empty( $body['draft'] ) ) {
		return array( 'post_status' => 'draft' );
	}
	if ( '' === $at ) {
		return array( 'post_status' => 'publish' );
	}
	$time = strtotime( $at );
	if ( ! $time || $time > time() + 91 * DAY_IN_SECONDS ) {
		throw new KDX_Error( 400, 'Jadwal terbitnya tidak valid. Paling jauh 90 hari dari sekarang.' );
	}
	$gmt = gmdate( 'Y-m-d H:i:s', $time );
	return array(
		// WordPress itself makes this "publish" when the time has come.
		'post_status'   => 'future',
		'post_date_gmt' => $gmt,
		'post_date'     => get_date_from_gmt( $gmt ),
	);
}

function kdx_create_chapter( $body ) {
	global $wpdb;
	$manga  = kdx_find_manga( kdx_text( $body, 'mangaId' ) );
	$number = isset( $body['number'] ) ? $body['number'] : null;
	if ( ! is_int( $number ) && ! is_float( $number ) || $number < 0 || $number > 1000000 ) {
		throw new KDX_Error( 400, 'Nomor chapter tidak valid.' );
	}
	$text    = kdx_number_text( $number );
	$title   = sanitize_text_field( mb_substr( kdx_text( $body, 'title' ), 0, 200 ) );
	$release = kdx_release( $body );
	$keys    = isset( $body['stagingKeys'] ) ? $body['stagingKeys'] : null;

	// Two requests for the same title wait for each other.
	$lock = substr( md5( DB_NAME . $wpdb->prefix ), 0, 12 ) . '-kdx-' . $manga->ID;
	if ( '1' !== (string) $wpdb->get_var( $wpdb->prepare( 'SELECT GET_LOCK(%s, 20)', $lock ) ) ) {
		throw new KDX_Error( 503, 'Situs sedang sibuk. Coba lagi sebentar lagi.' );
	}
	try {
		foreach ( kdx_chapters( $manga->ID ) as $chapter ) {
			if ( abs( $chapter['number'] - $number ) < 0.001 ) {
				throw new KDX_Error( 409, "Chapter $text sudah ada di situs ini." );
			}
		}
		$staged = kdx_staged( $keys );
		$slug   = preg_match( '/^[a-z0-9-]+$/D', $manga->post_name ) ? $manga->post_name : $manga->ID;
		$folder = "manga/$slug/$text-" . bin2hex( random_bytes( 4 ) );
		$pages  = kdx_keep_pages( $staged, $folder );
		$html   = '';
		foreach ( $pages as $index => $page ) {
			$html .= sprintf(
				'<img src="%s" alt="%s" width="%d" height="%d" />' . "\n",
				esc_url( $page['url'] ),
				esc_attr( kdx_plain( $manga->post_title ) . " chapter $text halaman " . ( $index + 1 ) ),
				$page['width'],
				$page['height']
			);
		}
		$id = wp_insert_post(
			wp_slash(
				$release + array(
					'post_type'     => 'post',
					'post_title'    => kdx_chapter_title( $manga, $text, $title ),
					'post_content'  => $html,
					'post_author'   => get_current_user_id(),
					'post_category' => kdx_categories( $manga ),
					// Set before the theme hears of the new post.
					'meta_input'    => array(
						KDX_SERIES => (string) $manga->ID,
						KDX_NUMBER => $text,
						KDX_FOLDER => $folder,
					),
				)
			),
			true
		);
		if ( is_wp_error( $id ) ) {
			kdx_delete_folder( $folder );
			throw new KDX_Error( 500, 'WordPress menolak menyimpan chapter ini. Coba lagi.' );
		}
		foreach ( $staged as $page ) {
			@unlink( $page['file'] ); // phpcs:ignore
		}
		return $id;
	} finally {
		$wpdb->query( $wpdb->prepare( 'SELECT RELEASE_LOCK(%s)', $lock ) );
	}
}

// The themes list titles by when they last changed.
add_action(
	'transition_post_status',
	function ( $new, $old, $post ) {
		global $wpdb;
		if ( 'publish' !== $new || 'publish' === $old || ! get_post_meta( $post->ID, KDX_FOLDER, true ) ) {
			return;
		}
		$manga = (int) get_post_meta( $post->ID, KDX_SERIES, true );
		$wpdb->update(
			$wpdb->posts,
			array(
				'post_modified'     => current_time( 'mysql' ),
				'post_modified_gmt' => current_time( 'mysql', true ),
			),
			array(
				'ID'        => $manga,
				'post_type' => KDX_MANGA,
			)
		);
		clean_post_cache( $manga );
	},
	10,
	3
);

// Pages go with their chapter, but not before it leaves the trash.
add_action(
	'before_delete_post',
	function ( $id ) {
		$folder = get_post_meta( $id, KDX_FOLDER, true );
		if ( $folder ) {
			kdx_delete_folder( $folder );
		}
	}
);
